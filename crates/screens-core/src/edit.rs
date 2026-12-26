//! Edits shared by the canvas, the CLI and (next) the MCP server. Every edit
//! changes the document, writes it back in canonical form and leaves
//! validation to the caller, so people and agents go through the same path.

use crate::breakpoints::{self, BreakpointError, FIXED_FIELDS, system_breakpoints};
use crate::model::{
    Area, CHILD_ORDER, Component, Direction, FILL, HUG, Layout, Modes, Node, NodeOverrides,
    NodeType, NumValue, Padding, Screen, ScreenBreakpoint, ScreenState, Severity, token_ref,
};
use crate::project::{Project, ProjectError};
use crate::resolve::{Rect, ResolvedNode, ResolvedScreen, place_from};
use crate::slots::Slots;
use crate::states::DEFAULT_STATE;
use crate::strings::is_string_ref;
use crate::tokens::ROOT;
use serde_json::Value as Json;

mod component_states;
mod promote;
mod sections;
mod states;
mod strings;
mod token_modes;
mod vector;
pub use component_states::{
    remove_component_state, replaced_reference, set_component_field, set_component_state,
};
pub use promote::{explored_changed, next_exploration, promote};
pub use sections::{
    NoteChange, SectionChange, new_section, place_screen, remove_section, reorder_section,
    set_section,
};
pub use states::{remove_state, rename_state, set_behavior_notes, set_layer_behavior, set_state};
pub use strings::{
    ComponentText, extract_component_string, extract_string, replaced_string, set_strings,
    string_files,
};
pub use token_modes::{set_token_mode, token_mode_file};
pub use vector::{add_path, combine_nodes, convert_to_path, edit_path_at};

#[derive(Debug, thiserror::Error)]
pub enum EditError {
    #[error("screen `{0}` does not exist")]
    NoScreen(String),
    #[error("component `{0}` does not exist")]
    NoComponent(String),
    #[error("section `{0}` does not exist")]
    NoSection(String),
    #[error("node `{0}` does not exist on this screen")]
    NoNode(String),
    #[error("`{0}` is inside a component instance; edit the instance or the component")]
    InsideInstance(String),
    #[error("`{0}` is placed by auto layout; reorder it or set `absolute: true` to move it freely")]
    InLayout(String),
    #[error("`{field}` of `{node}` is `{value}`; only plain numbers can be nudged")]
    NotNumeric {
        node: String,
        field: String,
        value: String,
    },
    #[error("invalid value for `{field}`: {reason}")]
    Invalid { field: String, reason: String },
    #[error(transparent)]
    Breakpoint(#[from] BreakpointError),
    #[error(transparent)]
    Save(#[from] ProjectError),
}

/// Which design of a screen an edit changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum At<'a> {
    /// The base design, which everything else builds on.
    #[default]
    Base,
    /// From this breakpoint up. A screen that does not use it yet gets it.
    Breakpoint(&'a str),
    /// This state, at every width. A screen that does not have it yet gets it.
    State(&'a str),
}

impl<'a> At<'a> {
    /// A state by name, where `default` is the base design.
    pub fn state(name: &'a str) -> Self {
        match name {
            DEFAULT_STATE => At::Base,
            name => At::State(name),
        }
    }

    /// The breakpoint must be one of the design system's.
    fn check(self, project: &Project) -> Result<(), EditError> {
        match self {
            At::Breakpoint(bp) => require_in_system(project, bp),
            At::Base | At::State(_) => Ok(()),
        }
    }
}

/// A breakpoint, or the base design for `None`.
impl<'a> From<Option<&'a str>> for At<'a> {
    fn from(breakpoint: Option<&'a str>) -> Self {
        breakpoint.map_or(At::Base, At::Breakpoint)
    }
}

/// How far from a path's outline, in points, a click still picks it.
pub const PATH_SLACK: f64 = 3.0;

/// The editable node under a point, topmost first. Nodes inside instances
/// resolve to the instance, which is what a designer placed.
///
/// A path takes clicks within `slack` points of its outline, so a canvas that
/// is zoomed out can pass more than [`PATH_SLACK`]. The space it encloses
/// counts too, filled or not, unless something other than a frame is there.
/// So does a path that shows through a frame with no fill.
pub fn hit_test(screen: &ResolvedScreen, x: f64, y: f64, slack: f64) -> Option<String> {
    struct Search<'a> {
        at: crate::path::Point,
        size: (f64, f64),
        slack: f64,
        /// The topmost path around the point.
        around: Option<&'a ResolvedNode>,
        /// The topmost frame there with no fill, which hides nothing.
        clear: Option<&'a ResolvedNode>,
    }
    impl<'a> Search<'a> {
        // Past a frame that fills the screen only its paths show
        // (`DisplayList::beyond_edges`), so `paths_only` skips the rest.
        fn go(&mut self, n: &'a ResolvedNode, mut paths_only: bool) -> Option<&'a ResolvedNode> {
            if n.opacity <= 0.0 {
                return None;
            }
            let inside = n.rect.contains_point(self.at.x, self.at.y);
            if n.clip && !inside {
                if !n.rect.covers_screen(self.size.0, self.size.1) {
                    return None;
                }
                paths_only = true;
            }
            if paths_only && n.kind == NodeType::Instance {
                return None;
            }
            // Children paint over their parent, later siblings over earlier ones.
            for c in n.children.iter().rev() {
                if let Some(hit) = self.go(c, paths_only) {
                    return Some(hit);
                }
            }
            let hit = match &n.path {
                Some(p) => {
                    if self.around.is_none() && p.data.contains(self.at, p.fill_rule) {
                        self.around = Some(n);
                    }
                    n.paints_at(self.at.x, self.at.y) || p.data.distance(self.at) <= self.slack
                }
                None => inside && !paths_only,
            };
            if hit && n.kind == NodeType::Frame && n.fill.is_none_or(|c| c.a <= 0.0) {
                self.clear = self.clear.or(Some(n));
                return None;
            }
            hit.then_some(n)
        }
    }
    let mut search = Search {
        at: crate::path::Point::new(x, y),
        size: (screen.width, screen.height),
        slack,
        around: None,
        clear: None,
    };
    let hit = screen
        .children
        .iter()
        .rev()
        .find_map(|n| search.go(n, false));
    // What the search passed on its way is above what it found.
    let node = match hit {
        Some(n) if n.kind == NodeType::Path => hit,
        Some(n) if n.kind != NodeType::Frame && search.clear.is_none() => hit,
        _ => search.around.or(search.clear).or(hit),
    };
    node.map(|n| editable_id(&n.id).to_owned())
}

/// `instance/inner/node` → `instance`.
pub fn editable_id(id: &str) -> &str {
    id.split('/').next().unwrap_or(id)
}

fn find<'a>(nodes: &'a mut [Node], id: &str) -> Option<&'a mut Node> {
    for n in nodes.iter_mut() {
        if n.id == id {
            return Some(n);
        }
        if let Some(found) = find(&mut n.children, id) {
            return Some(found);
        }
    }
    None
}

/// Whether the node's parent lays it out (so `x`/`y` are ignored).
fn placed_by_layout(slots: &Slots, nodes: &[Node], id: &str) -> Option<bool> {
    let node = find_ref(nodes, id)?;
    let (parent, _) = locate(nodes, id, None)?;
    let parent = parent.and_then(|p| find_ref(nodes, &p));
    let in_layout = parent.is_some_and(|p| slots.lays_out(p, node.slot.as_deref()));
    Some(in_layout && node.absolute != Some(true))
}

/// The ids of the layers in `parent` that are in the same slot, or `None` when
/// it is not an instance and so all of them are.
fn in_slot(nodes: &[Node], parent: Option<&str>, slot: Option<&str>) -> Option<Vec<String>> {
    let parent = find_ref(nodes, parent?)?;
    (parent.kind == NodeType::Instance).then(|| {
        let same = parent.children.iter().filter(|c| c.slot.as_deref() == slot);
        same.map(|c| c.id.clone()).collect()
    })
}

/// Where the layer at `index` in a slot goes among all the layers of its
/// instance, which `order` lists. `None` as the index is the end of the slot,
/// and `None` as the slot is a frame, where the two are the same.
fn full_index(order: &[String], slot: Option<&[String]>, index: Option<usize>) -> usize {
    let end = order.len();
    let Some(slot) = slot else {
        return index.unwrap_or(end).min(end);
    };
    let places = order.iter().enumerate().filter(|(_, id)| slot.contains(id));
    let places: Vec<usize> = places.map(|(i, _)| i).collect();
    match index.and_then(|i| places.get(i)) {
        Some(at) => *at,
        None => places.last().map_or(end, |last| last + 1),
    }
}

fn with_screen<T>(
    project: &mut Project,
    screen_id: &str,
    f: impl FnOnce(&mut Screen) -> Result<T, EditError>,
) -> Result<T, EditError> {
    let loaded = project
        .screens
        .get_mut(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?;
    let area = loaded.area();
    let mut doc = loaded.doc.clone();
    let out = f(&mut doc)?;
    project.save_screen(&doc, area)?;
    project.screens.get_mut(screen_id).unwrap().doc = doc;
    Ok(out)
}

fn check_editable(id: &str) -> Result<(), EditError> {
    if id.contains('/') {
        Err(EditError::InsideInstance(id.to_owned()))
    } else {
        Ok(())
    }
}

/// An exploration may use raw values where production may not, but components
/// are shared by both.
fn refuse_raw_values(
    project: &Project,
    screen_id: &str,
    node_id: &str,
    inner: &[String],
) -> Result<(), EditError> {
    let (_, found) = crate::resolve::resolve_screen(project, screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?;
    let raw: Vec<String> = found
        .iter()
        .filter(|d| d.code == "raw-value" && d.severity == Severity::Warning)
        .filter_map(|d| Some((editable_id(d.node.as_deref()?), d)))
        .filter(|(id, _)| *id == node_id || inner.iter().any(|i| i == id))
        .map(|(id, d)| format!("#{id}: {}", d.message))
        .collect();
    if raw.is_empty() {
        return Ok(());
    }
    Err(EditError::Invalid {
        field: "node".into(),
        reason: format!(
            "components are shared with production screens, so they can't have raw values\n{}",
            raw.join("\n")
        ),
    })
}

/// Turns a layer into a new component, `components/<component_id>.json`,
/// and puts an instance of it where the layer was. Where the layer sat
/// (`slot`, `x`, `y`, `absolute`) and how big it is stay on the instance; everything
/// else moves into the component. Each text inside becomes a string prop,
/// with its current text as the default, so instances can change it.
pub fn create_component(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    component_id: &str,
    name: &str,
) -> Result<(), EditError> {
    check_editable(node_id)?;
    if component_id.is_empty()
        || !component_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(EditError::Invalid {
            field: "id".into(),
            reason: "use letters, digits, `-` and `_`".into(),
        });
    }
    if project.components.contains_key(component_id) {
        return Err(EditError::Invalid {
            field: "id".into(),
            reason: format!("a component `{component_id}` already exists"),
        });
    }
    let screen = &project
        .screens
        .get(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?
        .doc;
    let node =
        find_ref(&screen.children, node_id).ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
    if matches!(node.kind, NodeType::Instance) {
        return Err(EditError::Invalid {
            field: "node".into(),
            reason: "this is already an instance of a component".into(),
        });
    }
    // Breakpoint changes to layers inside would have nothing to apply to.
    let mut inner = Vec::new();
    collect_ids(&node.children, &mut inner);
    if let Some(bp) = screen.breakpoints.iter().find_map(|(name, bp)| {
        let changed = inner.iter().any(|id| bp.overrides.contains_key(id));
        (changed || stored_order(bp, Some(node_id)).is_some()).then_some(name)
    }) {
        return Err(EditError::Invalid {
            field: "node".into(),
            reason: format!(
                "layers inside it change at the `{bp}` breakpoint; reset those changes first"
            ),
        });
    }

    if let Some(state) = screen.states.iter().find_map(|(name, state)| {
        let changed = inner.iter().any(|id| state.overrides.contains_key(id));
        let order = state.overrides.get(node_id);
        (changed || order.is_some_and(|f| f.contains_key(CHILD_ORDER))).then_some(name)
    }) {
        return Err(EditError::Invalid {
            field: "node".into(),
            reason: format!("layers inside it change in the `{state}` state; reset those first"),
        });
    }

    refuse_raw_values(project, screen_id, node_id, &inner)?;

    let mut root = serde_json::to_value(node).expect("nodes serialize");
    let obj = root.as_object_mut().expect("a node is an object");
    let mut instance = serde_json::Map::new();
    instance.insert("id".into(), Json::String(node_id.to_owned()));
    instance.insert("type".into(), Json::String("instance".into()));
    instance.insert("component".into(), Json::String(component_id.to_owned()));
    for key in ["slot", "x", "y", "absolute", "width", "height"] {
        if let Some(v) = obj.get(key) {
            instance.insert(key.into(), v.clone());
        }
    }
    for key in ["slot", "x", "y", "absolute"] {
        obj.remove(key);
    }
    obj.insert("id".into(), Json::String(component_id.to_owned()));

    // Text inside becomes props.
    let mut props = serde_json::Map::new();
    fn texts_to_props(v: &mut Json, props: &mut serde_json::Map<String, Json>) {
        let Some(o) = v.as_object_mut() else { return };
        if o.get("type").and_then(Json::as_str) == Some("text")
            && let Some(Json::String(text)) = o.get("text").cloned()
            && (token_ref(&text).is_none() || is_string_ref(&text))
        {
            let id = o.get("id").and_then(Json::as_str).unwrap_or("text");
            let mut name = prop_name(id);
            let base = name.clone();
            let mut n = 2;
            while props.contains_key(&name) {
                name = format!("{base}{n}");
                n += 1;
            }
            props.insert(
                name.clone(),
                serde_json::json!({ "type": "string", "default": text }),
            );
            o.insert("text".into(), Json::String(format!("{{props.{name}}}")));
        }
        if let Some(Json::Array(children)) = o.get_mut("children") {
            for c in children {
                texts_to_props(c, props);
            }
        }
    }
    texts_to_props(&mut root, &mut props);
    // A name that repeats such a text follows the prop too, as a field's
    // does its label, so that every instance is read out as it looks.
    fn names_to_props(v: &mut Json, props: &serde_json::Map<String, Json>) {
        if let Some(Json::String(label)) = v.pointer_mut("/a11y/label")
            && let Some((prop, _)) = props.iter().find(|(_, p)| p["default"] == **label)
        {
            *label = format!("{{props.{prop}}}");
        }
        if let Some(Json::Array(children)) = v.get_mut("children") {
            children.iter_mut().for_each(|c| names_to_props(c, props));
        }
    }
    names_to_props(&mut root, &props);

    let component: Component = serde_json::from_value(serde_json::json!({
        "format": crate::model::FORMAT_VERSION,
        "id": component_id,
        "name": name,
        "props": props,
        "root": root,
    }))
    .map_err(|e| EditError::Invalid {
        field: "component".into(),
        reason: e.to_string(),
    })?;
    let instance: Node =
        serde_json::from_value(Json::Object(instance)).map_err(|e| EditError::Invalid {
            field: "instance".into(),
            reason: e.to_string(),
        })?;

    let path = project.save_component(&component)?;
    let rel = path
        .strip_prefix(&project.root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    project.components.insert(
        component_id.to_owned(),
        crate::project::Loaded {
            path: rel,
            doc: component,
        },
    );
    with_screen(project, screen_id, |screen| {
        let n = find(&mut screen.children, node_id)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        *n = instance;
        // What is said about the layers inside goes on being about them.
        let moved = |id: &str| {
            let inside = inner.iter().any(|i| i == editable_id(id));
            inside.then(|| format!("{node_id}/{id}"))
        };
        for state in screen.states.values_mut() {
            if let Some(id) = state.focus.as_deref().and_then(moved) {
                state.focus = Some(id);
            }
        }
        let layers = std::mem::take(&mut screen.behavior.layers).into_iter();
        screen.behavior.layers = layers
            .map(|(id, does)| (moved(&id).unwrap_or(id), does))
            .collect();
        Ok(())
    })
}

/// `sign-in-label` → `signInLabel`, for a prop named after a layer.
fn prop_name(id: &str) -> String {
    let mut out = String::new();
    for (i, part) in id
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .enumerate()
    {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            if i == 0 {
                out.extend(first.to_lowercase());
            } else {
                out.extend(first.to_uppercase());
            }
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert_str(0, "text");
    }
    out
}

fn find_ref<'a>(nodes: &'a [Node], id: &str) -> Option<&'a Node> {
    nodes.iter().find_map(|n| {
        if n.id == id {
            Some(n)
        } else {
            find_ref(&n.children, id)
        }
    })
}

fn collect_ids(nodes: &[Node], out: &mut Vec<String>) {
    for n in nodes {
        out.push(n.id.clone());
        collect_ids(&n.children, out);
    }
}

/// Adds a comment to a screen, on a layer or at a point, and returns its id.
pub fn add_comment(
    project: &mut Project,
    screen_id: &str,
    comment: crate::model::Comment,
) -> Result<String, EditError> {
    if comment.text.trim().is_empty() {
        return Err(EditError::Invalid {
            field: "text".into(),
            reason: "a comment needs text".into(),
        });
    }
    with_screen(project, screen_id, |screen| {
        if let Some(node) = &comment.node
            && find(&mut screen.children, node).is_none()
        {
            return Err(EditError::NoNode(node.clone()));
        }
        if comment.w.is_some() != comment.h.is_some()
            || comment.w.is_some() && (comment.x.is_none() || comment.y.is_none())
            || [comment.w, comment.h]
                .iter()
                .flatten()
                .any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err(EditError::Invalid {
                field: "w".into(),
                reason: "an area needs x, y, w and h, with w and h zero or more".into(),
            });
        }
        let id = next_comment_id(&screen.comments);
        screen.comments.push(crate::model::Comment {
            id: id.clone(),
            ..comment
        });
        Ok(id)
    })
}

fn next_comment_id(comments: &[crate::model::Comment]) -> String {
    let mut n = comments.len() + 1;
    while comments.iter().any(|c| c.id == format!("c{n}")) {
        n += 1;
    }
    format!("c{n}")
}

/// Marks a comment resolved (or open again).
pub fn resolve_comment(
    project: &mut Project,
    screen_id: &str,
    comment_id: &str,
    resolved: bool,
) -> Result<(), EditError> {
    with_screen(project, screen_id, |screen| {
        let c = screen
            .comments
            .iter_mut()
            .find(|c| c.id == comment_id)
            .ok_or_else(|| EditError::Invalid {
                field: "comment".into(),
                reason: format!("no comment `{comment_id}`"),
            })?;
        c.resolved = resolved;
        Ok(())
    })
}

/// Adds a reply to a comment's thread.
pub fn reply_comment(
    project: &mut Project,
    screen_id: &str,
    comment_id: &str,
    reply: crate::model::Reply,
) -> Result<(), EditError> {
    if reply.text.trim().is_empty() {
        return Err(EditError::Invalid {
            field: "text".into(),
            reason: "a reply needs text".into(),
        });
    }
    with_screen(project, screen_id, |screen| {
        let c = screen
            .comments
            .iter_mut()
            .find(|c| c.id == comment_id)
            .ok_or_else(|| EditError::Invalid {
                field: "comment".into(),
                reason: format!("no comment `{comment_id}`"),
            })?;
        c.replies.push(reply);
        Ok(())
    })
}

/// Deletes a comment.
pub fn remove_comment(
    project: &mut Project,
    screen_id: &str,
    comment_id: &str,
) -> Result<(), EditError> {
    with_screen(project, screen_id, |screen| {
        let before = screen.comments.len();
        screen.comments.retain(|c| c.id != comment_id);
        if screen.comments.len() == before {
            return Err(EditError::Invalid {
                field: "comment".into(),
                reason: format!("no comment `{comment_id}`"),
            });
        }
        Ok(())
    })
}

/// Moves a node by a delta in points and saves the screen.
pub fn move_node(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    dx: f64,
    dy: f64,
) -> Result<(), EditError> {
    check_editable(node_id)?;
    let slots = Slots::of(project);
    with_screen(project, screen_id, |screen| {
        match placed_by_layout(&slots, &screen.children, node_id) {
            None => return Err(EditError::NoNode(node_id.to_owned())),
            Some(true) => return Err(EditError::InLayout(node_id.to_owned())),
            Some(false) => {}
        }
        let node = find(&mut screen.children, node_id).unwrap();
        for (field, slot, delta) in [("x", &mut node.x, dx), ("y", &mut node.y, dy)] {
            if delta == 0.0 {
                continue;
            }
            let current = match slot {
                None => 0.0,
                Some(NumValue::Num(v)) => *v,
                Some(NumValue::Ref(r)) => {
                    return Err(EditError::NotNumeric {
                        node: node_id.to_owned(),
                        field: field.into(),
                        value: r.clone(),
                    });
                }
            };
            // Whole points keep files tidy and diffs small.
            *slot = Some(NumValue::Num((current + delta).round()));
        }
        Ok(())
    })
}

/// Sets one field of a node to a JSON value (`null` removes it) and saves.
/// The node must still be valid afterwards, so typos are rejected.
pub fn set_field(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    field: &str,
    value: Json,
) -> Result<(), EditError> {
    check_editable(node_id)?;
    with_screen(project, screen_id, |screen| {
        let node = find(&mut screen.children, node_id)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        set_node_field(node, field, value)
    })
}

/// [`set_field`], on a node of a screen or a component.
fn set_node_field(node: &mut Node, field: &str, value: Json) -> Result<(), EditError> {
    if matches!(field, "id" | "children") {
        return Err(EditError::Invalid {
            field: field.into(),
            reason: "cannot be set this way".into(),
        });
    }
    if field == CHILD_ORDER {
        return Err(EditError::Invalid {
            field: field.into(),
            reason: "only breakpoints have it; the base order is the order of `children`, so reorder those".into(),
        });
    }
    if let Json::String(s) = &value
        && s.starts_with('{')
        && token_ref(s).is_none()
    {
        return Err(EditError::Invalid {
            field: field.into(),
            reason: format!("`{s}` is not a {{token}} reference"),
        });
    }
    let mut json = serde_json::to_value(&*node).expect("nodes serialize");
    let obj = json.as_object_mut().unwrap();
    if field.starts_with(PADDING_SIDE)
        && let Some(padding) = obj.get_mut("layout").and_then(|l| l.get_mut("padding"))
    {
        split_padding(padding);
    }
    // `style.color` style paths set nested fields.
    let mut parts = field.split('.').peekable();
    let mut target = obj;
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            if value.is_null() {
                target.remove(part);
            } else {
                target.insert(part.to_owned(), value.clone());
            }
            break;
        }
        let entry = target
            .entry(part.to_owned())
            .or_insert_with(|| Json::Object(Default::default()));
        target = entry.as_object_mut().ok_or_else(|| EditError::Invalid {
            field: field.into(),
            reason: format!("`{part}` is not an object"),
        })?;
    }
    *node = serde_json::from_value(json).map_err(|e| EditError::Invalid {
        field: field.into(),
        reason: e.to_string(),
    })?;
    Ok(())
}

/// The path of one side of a frame's padding, such as `layout.padding.top`.
const PADDING_SIDE: &str = "layout.padding.";

/// Writes one padding for all sides as four, so one can change on its own.
fn split_padding(padding: &mut Json) {
    if !padding.is_object() {
        *padding = serde_json::json!({
            "top": padding, "right": padding, "bottom": padding, "left": padding
        });
    }
}

/// Inserts a node into a frame (or at the top level when `parent` is `None`)
/// at `index`, or at the end. Ids must be unique on the screen.
///
/// `parent` can be an instance whose component has slots. The node's `slot`
/// says which one it goes in, and can be left out when there is only one;
/// `index` is then among the layers in that slot.
pub fn insert_node(
    project: &mut Project,
    screen_id: &str,
    parent: Option<&str>,
    index: Option<usize>,
    mut node: Node,
) -> Result<(), EditError> {
    if let Some(p) = parent {
        check_editable(p)?;
    }
    node.slot = choose_slot(project, screen_id, parent, node.slot.as_deref())?;
    with_screen(project, screen_id, |screen| {
        fn has_id(nodes: &[Node], id: &str) -> bool {
            nodes.iter().any(|n| n.id == id || has_id(&n.children, id))
        }
        fn check_ids(n: &Node, screen: &[Node]) -> Result<(), EditError> {
            if has_id(screen, &n.id) {
                return Err(EditError::Invalid {
                    field: "id".into(),
                    reason: format!("`{}` is already used on this screen", n.id),
                });
            }
            n.children.iter().try_for_each(|c| check_ids(c, screen))
        }
        check_ids(&node, &screen.children)?;
        let slot = in_slot(&screen.children, parent, node.slot.as_deref());
        let at = full_index(&child_ids(screen, parent), slot.as_deref(), index);
        siblings_mut(screen, parent).insert(at, node);
        Ok(())
    })
}

/// The slot that a layer put in `parent` goes in, which must be a frame or an
/// instance with slots. `None` for a frame and for the top level.
fn choose_slot(
    project: &Project,
    screen_id: &str,
    parent: Option<&str>,
    wanted: Option<&str>,
) -> Result<Option<String>, EditError> {
    let invalid = |field: &str, reason: String| EditError::Invalid {
        field: field.into(),
        reason,
    };
    let Some(id) = parent else {
        return match wanted {
            None => Ok(None),
            Some(_) => Err(invalid(
                "slot",
                "only layers in an instance have one; give the instance as `parent`".into(),
            )),
        };
    };
    let screen = project
        .screens
        .get(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?;
    let node =
        find_ref(&screen.doc.children, id).ok_or_else(|| EditError::NoNode(id.to_owned()))?;
    if !matches!(node.kind, NodeType::Frame | NodeType::Instance) {
        return Err(invalid("parent", format!("`{id}` is not a frame")));
    }
    let slot = Slots::of(project).choose(node, wanted);
    slot.map_err(|reason| invalid("slot", reason))
}

/// Removes a node and everything inside it, with what breakpoints and states
/// change on them, their place in any order those set, and their behavior.
pub fn remove_node(project: &mut Project, screen_id: &str, node_id: &str) -> Result<(), EditError> {
    check_editable(node_id)?;
    let system = system_names(project);
    with_screen(project, screen_id, |screen| {
        let (parent, at) = locate(&screen.children, node_id, None)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        let parent = parent.as_deref();
        let node = siblings_mut(screen, parent).remove(at);
        let mut gone = vec![node.id];
        collect_ids(&node.children, &mut gone);
        for overrides in all_overrides(screen) {
            overrides.retain(|id, _| !gone.contains(id));
        }
        // Focus and behavior can also be about a layer inside an instance.
        let gone = |id: &str| gone.iter().any(|g| g == editable_id(id));
        for state in screen.states.values_mut() {
            state.focus.take_if(|id| gone(id));
        }
        screen.behavior.layers.retain(|id, _| !gone(id));
        leave_state_orders(screen, parent, node_id);
        for entry in screen.breakpoints.values_mut() {
            if let Some(mut order) = stored_order(entry, parent) {
                order.retain(|id| id != node_id);
                store_order(entry, parent, Some(order));
            }
        }
        // Without the layer, an order may be the one there already is.
        for bp in &system {
            let entry = screen.breakpoints.get(bp);
            if entry.is_some_and(|e| stored_order(e, parent).is_some())
                && order_at(screen, &system, At::Breakpoint(bp), parent, true)
                    == order_at(screen, &system, At::Breakpoint(bp), parent, false)
            {
                let entry = screen.breakpoints.get_mut(bp).expect("just found");
                store_order(entry, parent, None);
            }
        }
        Ok(())
    })
}

/// Creates or replaces a whole screen.
/// The template every project has: one full-size auto layout column.
pub const BLANK_TEMPLATE: &str = "blank";

/// A screen to start from: a template's id, name, description and size.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TemplateInfo {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub width: f64,
    pub height: f64,
}

/// The templates a new screen can start from: Blank, then the project's own
/// `templates/*.json` (one named `blank` replaces the built-in).
pub fn templates(project: &Project) -> Vec<TemplateInfo> {
    let info = |s: &Screen| TemplateInfo {
        id: s.id.clone(),
        name: s.name.clone(),
        description: s.description.clone(),
        width: s.width,
        height: s.height,
    };
    let mut out = Vec::new();
    if !project.templates.contains_key(BLANK_TEMPLATE) {
        out.push(info(&blank_screen(390.0, 844.0)));
    }
    out.extend(project.templates.values().map(|t| info(&t.doc)));
    out
}

fn blank_screen(width: f64, height: f64) -> Screen {
    serde_json::from_value(serde_json::json!({
        "format": crate::model::FORMAT_VERSION,
        "id": BLANK_TEMPLATE,
        "name": "Blank",
        "description": "One auto layout column that fills the screen.",
        "width": width,
        "height": height,
        "children": [{
            "id": "page", "type": "frame", "name": "Page",
            "width": width, "height": height,
            "layout": { "direction": "column" }
        }]
    }))
    .expect("the blank template is a valid screen")
}

/// A new screen document from a template (default Blank), at a size. Layers
/// the template sizes to its full width or height are resized to match, so
/// a template's page frame always fills the new screen. Not written: pass it
/// to [`write_screen`].
pub fn screen_from_template(
    project: &Project,
    template: Option<&str>,
    id: &str,
    name: &str,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<Screen, EditError> {
    require_new_id(project, id)?;
    let template_id = template.unwrap_or(BLANK_TEMPLATE);
    let mut screen = match project.templates.get(template_id) {
        Some(t) => t.doc.clone(),
        None if template_id == BLANK_TEMPLATE => blank_screen(390.0, 844.0),
        None => {
            return Err(EditError::Invalid {
                field: "template".into(),
                reason: format!("no template `{template_id}`"),
            });
        }
    };
    size_new_screen(&mut screen, width, height)?;
    screen.id = id.to_owned();
    screen.name = name.to_owned();
    screen.explores = None;
    screen.explores_version = None;
    screen.description = None;
    screen.code = None;
    // The new screen keeps no breakpoint frames sized for the template.
    for bp in screen.breakpoints.values_mut() {
        bp.width = None;
        bp.height = None;
    }
    Ok(screen)
}

/// A new screen document with the design of another screen, breakpoints and
/// modes included, but not its comments or link to code. In
/// [`Area::Exploration`] it explores that screen, or the one that screen
/// explores itself. Not written: pass it to [`write_new_screen`].
pub fn screen_from_copy(
    project: &Project,
    from: &str,
    id: &str,
    name: &str,
    area: Area,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<Screen, EditError> {
    require_new_id(project, id)?;
    let source = project
        .screen(from)
        .ok_or_else(|| EditError::NoScreen(from.to_owned()))?;
    let mut screen = source.doc.clone();
    size_new_screen(&mut screen, width, height)?;
    match (area, source.area()) {
        (Area::Production, _) => {
            screen.explores = None;
            screen.explores_version = None;
        }
        (Area::Exploration, Area::Production) => {
            screen.explores = Some(from.to_owned());
            screen.explores_version = Some(promote::version(&source.doc));
        }
        // It is about the same screen, and started from the same design of it.
        (Area::Exploration, Area::Exploration) => {}
    }
    screen.id = id.to_owned();
    screen.name = name.to_owned();
    screen.code = None;
    screen.comments.clear();
    Ok(screen)
}

fn require_new_id(project: &Project, id: &str) -> Result<(), EditError> {
    if project.screens.contains_key(id) {
        return Err(EditError::Invalid {
            field: "id".into(),
            reason: format!("a screen `{id}` already exists"),
        });
    }
    Ok(())
}

fn size_new_screen(
    screen: &mut Screen,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<(), EditError> {
    let (w, h) = (
        width.unwrap_or(screen.width),
        height.unwrap_or(screen.height),
    );
    for (field, v) in [("width", w), ("height", h)] {
        if !v.is_finite() || v <= 0.0 {
            return Err(EditError::Invalid {
                field: field.into(),
                reason: "must be a positive number".into(),
            });
        }
    }
    resize_screen(screen, w, h);
    Ok(())
}

/// Changes the size of a screen's base design, and of the layers that fill its
/// full width or height with it.
pub(crate) fn resize_screen(screen: &mut Screen, width: f64, height: f64) {
    use crate::model::NumValue::Num;
    for n in &mut screen.children {
        for (v, from, to) in [
            (&mut n.width, screen.width, width),
            (&mut n.height, screen.height, height),
        ] {
            if matches!(v, Some(Num(x)) if *x == from) {
                *v = Some(Num(to));
            }
        }
    }
    screen.width = width;
    screen.height = height;
}

/// Writes a whole screen document: over the screen with its id, in the area
/// that one is in, or as a new production screen. An exploration keeps the
/// screen it explores when the document leaves that out.
pub fn write_screen(project: &mut Project, mut screen: Screen) -> Result<(), EditError> {
    let mut area = Area::Production;
    if let Some(old) = project.screen(&screen.id) {
        area = old.area();
        if area == Area::Exploration && screen.explores.is_none() {
            screen.explores = old.doc.explores.clone();
        }
        let same = area == Area::Exploration && screen.explores == old.doc.explores;
        screen.explores_version = old.doc.explores_version.clone().filter(|_| same);
    }
    save_in(project, screen, area)
}

/// Writes a screen the project does not have yet, in an area.
pub fn write_new_screen(
    project: &mut Project,
    screen: Screen,
    area: Area,
) -> Result<(), EditError> {
    require_new_id(project, &screen.id)?;
    save_in(project, screen, area)
}

/// Ids are file names, so they keep to what every system allows in one.
fn check_id(id: &str) -> Result<(), EditError> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if id.is_empty() || !id.chars().all(plain) {
        return Err(EditError::Invalid {
            field: "id".into(),
            reason: "use letters, digits, `-` and `_`".into(),
        });
    }
    Ok(())
}

fn save_in(project: &mut Project, screen: Screen, area: Area) -> Result<(), EditError> {
    check_id(&screen.id)?;
    let path = project.save_screen(&screen, area)?;
    let rel = path
        .strip_prefix(&project.root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    project.screens.insert(
        screen.id.clone(),
        crate::project::Loaded {
            path: rel,
            doc: screen,
        },
    );
    Ok(())
}

// MARK: Breakpoints

/// Adds one of the design system's breakpoints to a screen, or changes the
/// frame size of one it has. `None` keeps the default size.
pub fn add_breakpoint(
    project: &mut Project,
    screen_id: &str,
    name: &str,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<(), EditError> {
    require_in_system(project, name)?;
    for (field, v) in [("width", width), ("height", height)] {
        if v.is_some_and(|v| v <= 0.0) {
            return Err(EditError::Invalid {
                field: field.into(),
                reason: "must be positive".into(),
            });
        }
    }
    with_screen(project, screen_id, |screen| {
        let entry = screen.breakpoints.entry(name.to_owned()).or_default();
        if width.is_some() {
            entry.width = width;
        }
        if height.is_some() {
            entry.height = height;
        }
        Ok(())
    })
}

/// Removes a breakpoint and all its overrides from a screen.
pub fn remove_breakpoint(
    project: &mut Project,
    screen_id: &str,
    name: &str,
) -> Result<(), EditError> {
    with_screen(project, screen_id, |screen| {
        screen.breakpoints.remove(name).map(|_| ()).ok_or_else(|| {
            BreakpointError::NotOnScreen {
                screen: screen_id.to_owned(),
                breakpoint: name.to_owned(),
            }
            .into()
        })
    })
}

fn require_in_system(project: &Project, name: &str) -> Result<(), EditError> {
    let (system, _) = system_breakpoints(project);
    if system.iter().any(|b| b.name == name) {
        Ok(())
    } else {
        Err(BreakpointError::NotInSystem(name.to_owned()).into())
    }
}

/// Sets a field at a breakpoint or in a state, or on the base design. The first
/// two store the value as an override, which applies from that breakpoint up or
/// in that state at every width; `null` removes the override so the field is inherited again.
/// Using a breakpoint the screen does not have yet adds it. Setting one side
/// of a padding that is the same all around keeps the other sides.
pub fn set_field_at<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    field: &str,
    value: Json,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    let at = at.into();
    if at == At::Base {
        return set_field(project, screen_id, node_id, field, value);
    }
    check_editable(node_id)?;
    let root = field.split('.').next().unwrap_or(field);
    if FIXED_FIELDS.contains(&root) {
        return Err(EditError::Invalid {
            field: field.into(),
            reason: match at {
                At::State(_) => "cannot change in a state".into(),
                _ => "cannot change at a breakpoint".into(),
            },
        });
    }
    if let Json::String(s) = &value
        && s.starts_with('{')
        && token_ref(s).is_none()
    {
        return Err(EditError::Invalid {
            field: field.into(),
            reason: format!("`{s}` is not a {{token}} reference"),
        });
    }
    at.check(project)?;
    if root == CHILD_ORDER {
        return set_child_order(project, screen_id, node_id, field, &value, at);
    }
    // One padding for all sides there, from this breakpoint or a narrower
    // layout: the override needs all four, as it replaces that value.
    if let Some(side) = field.strip_prefix(PADDING_SIDE)
        && !value.is_null()
        && let Some(mut padding) = uniform_padding(project, screen_id, node_id, at)?
    {
        split_padding(&mut padding);
        padding[side] = value;
        let field = "layout.padding";
        return set_field_at(project, screen_id, node_id, field, padding, at);
    }
    // Overrides are kept as given, so put the sides in the format's order.
    let value = match serde_json::from_value::<Padding>(value.clone()) {
        Ok(sides @ Padding::Sides(_)) if field == "layout.padding" => {
            serde_json::to_value(sides).expect("padding serializes")
        }
        _ => value,
    };
    with_screen(project, screen_id, |screen| {
        let base = find(&mut screen.children, node_id)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?
            .clone();
        let overrides = overrides_at(screen, at)?;
        let fields = overrides.entry(node_id.to_owned()).or_default();
        set_path(fields, field, value)?;
        prune(overrides, node_id);
        // The node must still be valid with the override applied.
        let mut json = serde_json::to_value(&base).expect("nodes serialize");
        if let (Some(obj), Some(fields)) = (json.as_object_mut(), overrides.get(node_id)) {
            breakpoints::merge(obj, fields);
            // An order is not a field of the node.
            obj.remove(CHILD_ORDER);
        }
        serde_json::from_value::<Node>(json).map_err(|e| EditError::Invalid {
            field: field.into(),
            reason: e.to_string(),
        })?;
        drop_empty_state(screen, at);
        Ok(())
    })
}

/// Sets the mode a collection has on a screen (`node_id` is `None`), or on a
/// frame or instance and everything in it. `None` as the mode goes back to
/// inheriting. At a breakpoint it applies from there up. A state can only set
/// one on a frame or instance.
pub fn set_mode<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: Option<&str>,
    collection: &str,
    mode: Option<&str>,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    let at = at.into();
    let mut collection = collection.to_owned();
    let mut mode = mode.map(str::to_owned);
    let invalid = |reason: String| EditError::Invalid {
        field: "modes".into(),
        reason,
    };
    // Clearing works for names the design system no longer has.
    if let Some(m) = &mode {
        let named = project
            .modes
            .named(&Modes::from([(collection.clone(), m.clone())]))
            .map_err(invalid)?;
        for (c, m) in named {
            (collection, mode) = (c, Some(m));
        }
    }
    if let Some(id) = node_id {
        check_editable(id)?;
    }
    at.check(project)?;
    if matches!(at, At::State(_)) && node_id.is_none() {
        return Err(invalid(
            "a state can't set a mode for the whole screen; set it on a frame".into(),
        ));
    }
    with_screen(project, screen_id, |screen| {
        if let Some(id) = node_id {
            let node = find(&mut screen.children, id);
            let node = node.ok_or_else(|| EditError::NoNode(id.to_owned()))?;
            if !matches!(node.kind, NodeType::Frame | NodeType::Instance) && mode.is_some() {
                return Err(invalid(format!(
                    "only screens, frames and instances have modes; put `{id}` in a frame"
                )));
            }
            if at == At::Base {
                match mode {
                    Some(m) => node.modes.insert(collection, m),
                    None => node.modes.remove(&collection),
                };
                return Ok(());
            }
        }
        let Some(id) = node_id else {
            if let At::Breakpoint(bp) = at {
                let modes = &mut screen.breakpoints.entry(bp.to_owned()).or_default().modes;
                match mode {
                    Some(m) => modes.insert(collection, Some(m)),
                    None => modes.remove(&collection),
                };
                return Ok(());
            }
            match mode {
                Some(m) => screen.modes.insert(collection, m),
                None => screen.modes.remove(&collection),
            };
            return Ok(());
        };
        let overrides = overrides_at(screen, at)?;
        let fields = overrides.entry(id.to_owned()).or_default();
        let modes = fields
            .entry("modes")
            .or_insert_with(|| Json::Object(Default::default()));
        if !modes.is_object() {
            *modes = Json::Object(Default::default());
        }
        let modes = modes.as_object_mut().expect("made an object above");
        match mode {
            Some(m) => modes.insert(collection, Json::String(m)),
            None => modes.remove(&collection),
        };
        prune(overrides, id);
        drop_empty_state(screen, at);
        Ok(())
    })
}

/// Sets `a.b.c` inside an override map; `null` removes it.
fn set_path(
    fields: &mut serde_json::Map<String, Json>,
    field: &str,
    value: Json,
) -> Result<(), EditError> {
    let mut parts = field.split('.').peekable();
    let mut target = fields;
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            if value.is_null() {
                target.remove(part);
            } else {
                target.insert(part.to_owned(), value);
            }
            return Ok(());
        }
        let entry = target
            .entry(part.to_owned())
            .or_insert_with(|| Json::Object(Default::default()));
        if !entry.is_object() {
            // A whole-value override (e.g. `padding: 8`) becomes per-field.
            *entry = Json::Object(Default::default());
        }
        target = entry.as_object_mut().unwrap();
    }
    Ok(())
}

/// Drops empty objects left behind by removed overrides.
fn prune(overrides: &mut NodeOverrides, node_id: &str) {
    fn empty_out(obj: &mut serde_json::Map<String, Json>) {
        obj.retain(|_, v| {
            if let Json::Object(inner) = v {
                empty_out(inner);
                !inner.is_empty()
            } else {
                true
            }
        });
    }
    if let Some(fields) = overrides.get_mut(node_id) {
        empty_out(fields);
        if fields.is_empty() {
            overrides.remove(node_id);
        }
    }
}

/// What every breakpoint and state of a screen changes.
fn all_overrides(screen: &mut Screen) -> impl Iterator<Item = &mut NodeOverrides> {
    let wider = screen.breakpoints.values_mut().map(|b| &mut b.overrides);
    wider.chain(screen.states.values_mut().map(|s| &mut s.overrides))
}

/// Takes a layer out of the orders that states give the layers of `parent`.
fn leave_state_orders(screen: &mut Screen, parent: Option<&str>, node_id: &str) {
    let Some(parent) = parent else { return };
    for state in screen.states.values_mut() {
        let fields = state.overrides.get_mut(parent);
        let Some(order) = fields.and_then(|f| f.get_mut(CHILD_ORDER)?.as_array_mut()) else {
            continue;
        };
        order.retain(|id| id != node_id);
        if order.is_empty() {
            let fields = state.overrides.get_mut(parent).expect("just found");
            fields.remove(CHILD_ORDER);
            prune(&mut state.overrides, parent);
        }
    }
}

/// A layer's padding there, when it is one value for all sides.
fn uniform_padding(
    project: &Project,
    screen_id: &str,
    node_id: &str,
    at: At,
) -> Result<Option<Json>, EditError> {
    let mut children = layers_at(project, screen_id, at)?;
    let layout = find(&mut children, node_id).and_then(|n| n.layout.as_ref());
    Ok(layout.and_then(|l| match &l.padding {
        Some(Padding::All(v)) => Some(serde_json::to_value(v).expect("sizes serialize")),
        _ => None,
    }))
}

/// A screen's layers as an edit there finds them. A breakpoint or state the
/// screen does not have yet changes nothing.
fn layers_at(project: &Project, screen_id: &str, at: At) -> Result<Vec<Node>, EditError> {
    let screen = &project
        .screens
        .get(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?
        .doc;
    let (shown, _) = match at {
        At::Base => return Ok(screen.children.clone()),
        At::Breakpoint(bp) if screen.breakpoints.contains_key(bp) => {
            breakpoints::screen_at(project, screen_id, Some(bp))?
        }
        At::Breakpoint(bp) => {
            let mut probe = project.clone();
            let screen = &mut probe.screens.get_mut(screen_id).expect("just found").doc;
            screen.breakpoints.entry(bp.to_owned()).or_default();
            breakpoints::screen_at(&probe, screen_id, Some(bp))?
        }
        At::State(name) => {
            match breakpoints::screen_in_state(project, screen_id, None, Some(name)) {
                Err(BreakpointError::NoState { .. } | BreakpointError::NotDesigned(_)) => {
                    return Ok(screen.children.clone());
                }
                found => found?,
            }
        }
    };
    Ok(shown.screen.children)
}

/// The overrides an edit there changes, added if the screen has none yet.
fn overrides_at<'a>(screen: &'a mut Screen, at: At) -> Result<&'a mut NodeOverrides, EditError> {
    match at {
        At::Base => unreachable!("the base design has no overrides"),
        At::Breakpoint(bp) => {
            let entry = screen.breakpoints.entry(bp.to_owned()).or_default();
            Ok(&mut entry.overrides)
        }
        At::State(name) => {
            let entry = screen.states.entry(name.to_owned()).or_default();
            if let Some(shown) = &entry.screen {
                return Err(BreakpointError::OtherScreen {
                    state: name.to_owned(),
                    shown: shown.clone(),
                }
                .into());
            }
            Ok(&mut entry.overrides)
        }
    }
}

/// Removes a state that no longer says anything, once its last override goes.
fn drop_empty_state(screen: &mut Screen, at: At) {
    if let At::State(name) = at
        && screen.states.get(name) == Some(&ScreenState::default())
    {
        screen.states.remove(name);
    }
}

/// Moves a node at a breakpoint or in a state by storing its new position as an override.
pub fn move_node_at<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    dx: f64,
    dy: f64,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    let at = at.into();
    if at == At::Base {
        return move_node(project, screen_id, node_id, dx, dy);
    }
    check_editable(node_id)?;
    at.check(project)?;
    let mut children = layers_at(project, screen_id, at)?;
    match placed_by_layout(&Slots::of(project), &children, node_id) {
        None => return Err(EditError::NoNode(node_id.to_owned())),
        Some(true) => return Err(EditError::InLayout(node_id.to_owned())),
        Some(false) => {}
    }
    let node = find(&mut children, node_id).unwrap();
    for (field, current, delta) in [("x", &node.x, dx), ("y", &node.y, dy)] {
        if delta == 0.0 {
            continue;
        }
        let current = match current {
            None => 0.0,
            Some(NumValue::Num(v)) => *v,
            Some(NumValue::Ref(r)) => {
                return Err(EditError::NotNumeric {
                    node: node_id.to_owned(),
                    field: field.into(),
                    value: r.clone(),
                });
            }
        };
        let value = Json::from((current + delta).round());
        set_field_at(project, screen_id, node_id, field, value, at)?;
    }
    Ok(())
}

/// Inserts a node. At a breakpoint, the node is added to the base design
/// hidden, and shown from that breakpoint up. `index` is then its place among
/// its siblings as they are ordered at that breakpoint; in the base design it
/// follows the same sibling. In a state, likewise, it shows only there.
pub fn insert_node_at<'a>(
    project: &mut Project,
    screen_id: &str,
    parent: Option<&str>,
    index: Option<usize>,
    mut node: Node,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    let design = at.into();
    if design == At::Base {
        return insert_node(project, screen_id, parent, index, node);
    }
    design.check(project)?;
    if let Some(p) = parent {
        check_editable(p)?;
    }
    node.slot = choose_slot(project, screen_id, parent, node.slot.as_deref())?;
    let id = node.id.clone();
    node.visible = Some(false);
    let system = system_names(project);
    let screen = &project
        .screens
        .get(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?
        .doc;
    let mut order = order_at(screen, &system, design, parent, true);
    let slot = in_slot(&screen.children, parent, node.slot.as_deref());
    let at = full_index(&order, slot.as_deref(), index);
    // Counted among the layers of its own slot, as `insert_node` does.
    let same = |ids: &[String]| -> Vec<String> {
        let ids = ids
            .iter()
            .filter(|id| slot.as_ref().is_none_or(|s| s.contains(id)));
        ids.cloned().collect()
    };
    let base_index = index.map(|_| match same(&order[..at]).last() {
        None => 0,
        Some(before) => {
            let base = same(&child_ids(screen, parent));
            let found = base.iter().position(|id| id == before);
            found.map_or(base.len(), |i| i + 1)
        }
    });
    order.insert(at, id.clone());
    insert_node(project, screen_id, parent, base_index, node)?;
    with_screen(project, screen_id, |screen| {
        if order_at(screen, &system, design, parent, true) != order {
            set_order(screen, &system, design, parent, Some(order))?;
        }
        Ok(())
    })?;
    set_field_at(project, screen_id, &id, "visible", Json::Bool(true), design)
}

/// Removes a node, or hides it from a breakpoint up or in a state.
pub fn remove_node_at<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    match at.into() {
        At::Base => remove_node(project, screen_id, node_id),
        at => set_field_at(
            project,
            screen_id,
            node_id,
            "visible",
            Json::Bool(false),
            at,
        ),
    }
}

// MARK: Child order at breakpoints and in states

/// The design system's breakpoints, narrowest first, as their orders cascade.
fn system_names(project: &Project) -> Vec<String> {
    let (system, _) = system_breakpoints(project);
    system.into_iter().map(|b| b.name).collect()
}

/// The ids of a frame's children, or of the top-level layers for `None`, in
/// the base design.
fn child_ids(screen: &Screen, parent: Option<&str>) -> Vec<String> {
    let children = match parent {
        None => Some(&screen.children),
        Some(p) => find_ref(&screen.children, p).map(|n| &n.children),
    };
    children
        .into_iter()
        .flatten()
        .map(|n| n.id.clone())
        .collect()
}

/// The order this breakpoint itself gives the children of `parent`.
fn stored_order(entry: &ScreenBreakpoint, parent: Option<&str>) -> Option<Vec<String>> {
    match parent {
        None => (!entry.child_order.is_empty()).then(|| entry.child_order.clone()),
        Some(p) => breakpoints::id_list(entry.overrides.get(p)?.get(CHILD_ORDER)?),
    }
}

fn store_order(entry: &mut ScreenBreakpoint, parent: Option<&str>, order: Option<Vec<String>>) {
    let order = order.filter(|o| !o.is_empty());
    match parent {
        None => entry.child_order = order.unwrap_or_default(),
        Some(p) => {
            let fields = entry.overrides.entry(p.to_owned()).or_default();
            match order {
                Some(order) => fields.insert(CHILD_ORDER.into(), Json::from(order)),
                None => fields.remove(CHILD_ORDER),
            };
            prune(&mut entry.overrides, p);
        }
    }
}

/// The order a state gives the children of `parent`. It has none for the
/// screen's top-level layers.
fn state_order(state: &ScreenState, parent: Option<&str>) -> Option<Vec<String>> {
    breakpoints::id_list(state.overrides.get(parent?)?.get(CHILD_ORDER)?)
}

/// The order of `parent`'s children at a breakpoint: the base order, then
/// that of each breakpoint up to it, with or without its own.
fn order_at(
    screen: &Screen,
    system: &[String],
    at: At,
    parent: Option<&str>,
    own: bool,
) -> Vec<String> {
    let mut ids = child_ids(screen, parent);
    let breakpoint = match at {
        At::Base => return ids,
        At::Breakpoint(name) => name,
        // At any width, so on top of the base order.
        At::State(name) => {
            let entry = screen.states.get(name).filter(|_| own);
            if let Some(order) = entry.and_then(|s| state_order(s, parent)) {
                breakpoints::apply_order(&mut ids, &order, String::clone);
            }
            return ids;
        }
    };
    for name in system {
        if name == breakpoint && !own {
            break;
        }
        let entry = screen.breakpoints.get(name);
        if let Some(order) = entry.and_then(|e| stored_order(e, parent)) {
            breakpoints::apply_order(&mut ids, &order, String::clone);
        }
        if name == breakpoint {
            break;
        }
    }
    ids
}

/// Gives the children of `parent` an order from a breakpoint up or in a state.
/// `None` goes back to the order they have there without it, and so does an
/// order that is the same as that one.
fn set_order(
    screen: &mut Screen,
    system: &[String],
    at: At,
    parent: Option<&str>,
    order: Option<Vec<String>>,
) -> Result<(), EditError> {
    let inherited = order_at(screen, system, at, parent, false);
    match at {
        At::Base => unreachable!("the base order is the order of the layers"),
        At::Breakpoint(bp) => {
            let entry = screen.breakpoints.entry(bp.to_owned()).or_default();
            store_order(entry, parent, order.filter(|o| *o != inherited));
        }
        At::State(_) => {
            // Where a breakpoint has another order, a state can want this one.
            let elsewhere = screen.breakpoints.values();
            let elsewhere = elsewhere.filter_map(|b| stored_order(b, parent)).count() > 0;
            let order = order.filter(|o| elsewhere || *o != inherited);
            let Some(parent) = parent else {
                return match order {
                    None => Ok(()),
                    Some(_) => Err(EditError::Invalid {
                        field: "index".into(),
                        reason: "a state can only reorder layers that are in a frame".into(),
                    }),
                };
            };
            let overrides = overrides_at(screen, at)?;
            let fields = overrides.entry(parent.to_owned()).or_default();
            match order {
                Some(order) => fields.insert(CHILD_ORDER.into(), Json::from(order)),
                None => fields.remove(CHILD_ORDER),
            };
            prune(overrides, parent);
            drop_empty_state(screen, at);
        }
    }
    Ok(())
}

/// `set` for a frame's `childOrder`. `null` goes back to the order narrower
/// layouts have. The list may leave layers out; the whole order is stored.
fn set_child_order(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    field: &str,
    value: &Json,
    at: At,
) -> Result<(), EditError> {
    let invalid = |reason: String| EditError::Invalid {
        field: field.into(),
        reason,
    };
    let system = system_names(project);
    with_screen(project, screen_id, |screen| {
        let node = find_ref(&screen.children, node_id)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        if !matches!(node.kind, NodeType::Frame | NodeType::Instance) {
            return Err(invalid(format!("`{node_id}` is not a frame")));
        }
        let mut order = order_at(screen, &system, at, Some(node_id), false);
        if value.is_null() {
            return set_order(screen, &system, at, Some(node_id), None);
        }
        let wanted = breakpoints::id_list(value)
            .filter(|_| field == CHILD_ORDER)
            .ok_or_else(|| invalid("must be a list of the ids of the frame's layers".into()))?;
        for (i, id) in wanted.iter().enumerate() {
            if !order.contains(id) {
                return Err(invalid(format!("`{id}` is not directly in `{node_id}`")));
            }
            if wanted[..i].contains(id) {
                return Err(invalid(format!("`{id}` is listed twice")));
            }
        }
        breakpoints::apply_order(&mut order, &wanted, String::clone);
        set_order(screen, &system, at, Some(node_id), Some(order))
    })
}

/// Moves a node to `index` among its siblings, in the base design or from a
/// breakpoint up. At a breakpoint, `index` is in the order shown there, and
/// `None` puts all the siblings back in the order narrower layouts have. In an
/// instance, the siblings are the layers in the same slot.
pub fn reorder_node_at<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    index: Option<usize>,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    let design = at.into();
    if design == At::Base {
        let index = index.ok_or_else(|| EditError::Invalid {
            field: "index".into(),
            reason: "only the order of a breakpoint or state can be reset; give a position".into(),
        })?;
        return reorder_node(project, screen_id, node_id, index);
    }
    check_editable(node_id)?;
    design.check(project)?;
    let system = system_names(project);
    with_screen(project, screen_id, |screen| {
        let (parent, _) = locate(&screen.children, node_id, None)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        let parent = parent.as_deref();
        let order = index.map(|index| {
            let mut order = order_at(screen, &system, design, parent, true);
            let node = find_ref(&screen.children, node_id).expect("just located");
            let slot = in_slot(&screen.children, parent, node.slot.as_deref());
            order.retain(|id| id != node_id);
            let at = full_index(&order, slot.as_deref(), Some(index));
            order.insert(at, node_id.to_owned());
            order
        });
        set_order(screen, &system, design, parent, order)
    })
}

// MARK: Structure: order, groups

/// Where a node sits: its parent frame (`None` at the top level) and its
/// index among its siblings.
fn locate(nodes: &[Node], id: &str, parent: Option<&str>) -> Option<(Option<String>, usize)> {
    for (i, n) in nodes.iter().enumerate() {
        if n.id == id {
            return Some((parent.map(str::to_owned), i));
        }
        if let Some(found) = locate(&n.children, id, Some(&n.id)) {
            return Some(found);
        }
    }
    None
}

fn siblings_mut<'a>(screen: &'a mut Screen, parent: Option<&str>) -> &'a mut Vec<Node> {
    match parent {
        None => &mut screen.children,
        Some(p) => {
            &mut find(&mut screen.children, p)
                .expect("parent was located")
                .children
        }
    }
}

fn resolved_node<'a>(nodes: &'a [ResolvedNode], id: &str) -> Option<&'a ResolvedNode> {
    nodes.iter().find_map(|n| {
        if n.id == id {
            Some(n)
        } else {
            resolved_node(&n.children, id)
        }
    })
}

fn resolved_rect(screen: &ResolvedScreen, id: &str) -> Option<Rect> {
    resolved_node(&screen.children, id).map(|n| n.rect)
}

/// How far to change a layer's `x` to move it `dx` to the right as drawn: the
/// other way in a frame that is turned around, for [`move_node_at`].
pub fn stored_dx(resolved: &ResolvedScreen, node_id: &str, dx: f64) -> f64 {
    let flipped = resolved
        .walk()
        .iter()
        .any(|(n, _)| n.flipped && n.children.iter().any(|c| c.id == node_id));
    if flipped { -dx } else { dx }
}

/// Moves a screen to `index` in the project's screen order (as listed in
/// `screens.json`) and saves the manifest. Files are not renamed.
pub fn reorder_screen(
    project: &mut Project,
    screen_id: &str,
    index: usize,
) -> Result<(), EditError> {
    if !project.screens.contains_key(screen_id) {
        return Err(EditError::NoScreen(screen_id.into()));
    }
    if !project.is_production(screen_id) {
        return Err(EditError::Invalid {
            field: "screen".into(),
            reason: format!(
                "`{screen_id}` is an exploration, so it has no place in the screen order"
            ),
        });
    }
    let mut order = project.screen_order();
    order.retain(|id| id != screen_id);
    order.insert(index.min(order.len()), screen_id.to_owned());
    project.manifest.screens = order;
    project.save_manifest()?;
    Ok(())
}

/// Moves a node to `index` among its siblings. Later siblings paint over
/// earlier ones and come later in auto layout and reading order, so this is
/// both "bring forward / send backward" and reordering. This is the base
/// order, which breakpoints have too unless they set their own (see
/// [`reorder_node_at`]).
pub fn reorder_node(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    index: usize,
) -> Result<(), EditError> {
    check_editable(node_id)?;
    with_screen(project, screen_id, |screen| {
        let (parent, at) = locate(&screen.children, node_id, None)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        let parent = parent.as_deref();
        let node = siblings_mut(screen, parent).remove(at);
        let slot = in_slot(&screen.children, parent, node.slot.as_deref());
        let to = full_index(&child_ids(screen, parent), slot.as_deref(), Some(index));
        siblings_mut(screen, parent).insert(to, node);
        Ok(())
    })
}

/// Turns a frame into an auto layout stack. A frame that holds layers also
/// switches fixed widths and heights to hug, as design tools do, so it grows
/// and shrinks with its content; `fill` sizes stay. An empty frame keeps its
/// size so it does not collapse.
pub fn add_auto_layout_at<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    direction: Direction,
    at: impl Into<At<'a>>,
) -> Result<(), EditError> {
    check_editable(node_id)?;
    let at = at.into();
    let mut nodes = layers_at(project, screen_id, at)?;
    let node = find(&mut nodes, node_id).ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
    if node.kind != NodeType::Frame {
        return Err(EditError::Invalid {
            field: "layout".into(),
            reason: format!("`{node_id}` is not a frame; group it first"),
        });
    }
    if node.layout.is_some() {
        return Ok(());
    }
    let holds_layers = node.children.iter().any(|c| c.absolute != Some(true));
    let fixed = |v: &Option<NumValue>| match v {
        Some(NumValue::Ref(s)) => s != HUG && s != FILL,
        Some(NumValue::Num(_)) => true,
        None => false,
    };
    let to_hug: Vec<&str> = [("width", &node.width), ("height", &node.height)]
        .into_iter()
        .filter(|(_, v)| holds_layers && fixed(v))
        .map(|(f, _)| f)
        .collect();
    let layout = serde_json::to_value(Layout {
        direction,
        wrap: None,
        gap: None,
        padding: None,
        align: None,
        justify: None,
    })
    .expect("layouts serialize");
    set_field_at(project, screen_id, node_id, "layout", layout, at)?;
    for field in to_hug {
        // Frames hug by default, so the base design drops the size; a
        // breakpoint or state says so to override the size it starts from.
        let value = if at != At::Base {
            Json::from(HUG)
        } else {
            Json::Null
        };
        set_field_at(project, screen_id, node_id, field, value, at)?;
    }
    Ok(())
}

/// Wraps sibling nodes in a new frame that hugs them, in place of the first
/// of them. `resolved` is the screen's base design, which gives where each
/// node is drawn so nothing moves on the canvas.
///
/// With a `layout` direction the frame is an auto layout stack that places
/// them, in the order they have, with no gap of its own. It fills the width
/// or height of an auto layout frame it is in where one of them does, so a
/// layer that filled its frame still does.
pub fn group_nodes(
    project: &mut Project,
    screen_id: &str,
    resolved: &ResolvedScreen,
    node_ids: &[String],
    group_id: &str,
    layout: Option<Direction>,
) -> Result<(), EditError> {
    if node_ids.is_empty() {
        return Err(EditError::Invalid {
            field: "nodes".into(),
            reason: "name at least one node to group".into(),
        });
    }
    node_ids.iter().try_for_each(|id| check_editable(id))?;
    let system = system_names(project);
    let slots = Slots::of(project);
    with_screen(project, screen_id, |screen| {
        if locate(&screen.children, group_id, None).is_some() {
            return Err(EditError::Invalid {
                field: "id".into(),
                reason: format!("`{group_id}` is already used on this screen"),
            });
        }
        let mut place: Option<(Option<String>, Option<String>)> = None;
        let mut indices = Vec::new();
        for id in node_ids {
            let (p, i) = locate(&screen.children, id, None)
                .ok_or_else(|| EditError::NoNode(id.to_owned()))?;
            let slot = find_ref(&screen.children, id).and_then(|n| n.slot.clone());
            let here = (p, slot);
            if place.as_ref().is_some_and(|other| *other != here) {
                return Err(EditError::Invalid {
                    field: "nodes".into(),
                    reason: "only layers in the same frame can be grouped".into(),
                });
            }
            place = Some(here);
            if !indices.contains(&i) {
                indices.push(i);
            }
        }
        let (parent, slot) = place.unwrap_or_default();
        // Breakpoints that order these layers keep their order, with the
        // group where the first of them was.
        let mut orders = Vec::new();
        for bp in &system {
            let entry = screen.breakpoints.get(bp);
            if entry.is_some_and(|e| stored_order(e, parent.as_deref()).is_some()) {
                let mut outer =
                    order_at(screen, &system, At::Breakpoint(bp), parent.as_deref(), true);
                let inner: Vec<String> = outer
                    .iter()
                    .filter(|id| node_ids.contains(id))
                    .cloned()
                    .collect();
                outer.retain(|id| *id == inner[0] || !inner.contains(id));
                for id in outer.iter_mut().filter(|id| **id == inner[0]) {
                    *id = group_id.to_owned();
                }
                orders.push((bp, outer, inner));
            }
        }
        let rect = |id: &str| resolved_rect(resolved, id).unwrap_or_default();
        let around = parent
            .as_deref()
            .and_then(|p| find_ref(&screen.children, p));
        let frame = around
            .and_then(|p| resolved_node(&resolved.children, &slots.frame_id(p, slot.as_deref())));
        let place = |r: Rect| frame.map_or((r.x, r.y), |f| f.place_of(r));
        let parent_layout = around.is_some_and(|p| slots.lays_out(p, slot.as_deref()));

        indices.sort_unstable();
        let siblings = siblings_mut(screen, parent.as_deref());
        let mut members: Vec<Node> = indices.iter().rev().map(|&i| siblings.remove(i)).collect();
        members.reverse();
        let rects: Vec<Rect> = members.iter().map(|n| rect(&n.id)).collect();
        let min_x = rects.iter().map(|r| r.x).fold(f64::INFINITY, f64::min);
        let min_y = rects.iter().map(|r| r.y).fold(f64::INFINITY, f64::min);
        let max_x = rects.iter().map(|r| r.x + r.w).fold(min_x, f64::max);
        let max_y = rects.iter().map(|r| r.y + r.h).fold(min_y, f64::max);
        let bounds = Rect {
            x: min_x,
            y: min_y,
            w: max_x - min_x,
            h: max_y - min_y,
        };
        // The group is turned around if the frame it goes in is.
        let flipped = frame.is_some_and(|f| f.flipped);
        for (n, r) in members.iter_mut().zip(&rects) {
            if layout.is_some() {
                n.x = None;
                n.y = None;
            } else {
                let (x, y) = place_from(bounds, flipped, *r);
                n.x = Some(NumValue::Num(x.round()));
                n.y = Some(NumValue::Num(y.round()));
            }
            n.absolute = None;
            n.slot = None;
        }
        let mut group: Node = serde_json::from_value(serde_json::json!({
            "id": group_id, "type": "frame",
            "name": if layout.is_some() { "Stack" } else { "Group" },
        }))
        .expect("a frame with an id is a node");
        if let Some(direction) = layout {
            group.layout = Some(Layout {
                direction,
                wrap: None,
                gap: None,
                padding: None,
                align: None,
                justify: None,
            });
            let fills = |v: &Option<NumValue>| matches!(v, Some(NumValue::Ref(s)) if s == FILL);
            if parent_layout {
                if members.iter().any(|n| fills(&n.width)) {
                    group.width = Some(NumValue::Ref(FILL.into()));
                }
                if members.iter().any(|n| fills(&n.height)) {
                    group.height = Some(NumValue::Ref(FILL.into()));
                }
            }
        }
        if !parent_layout {
            let (x, y) = place(bounds);
            group.x = Some(NumValue::Num(x.round()));
            group.y = Some(NumValue::Num(y.round()));
        }
        group.slot = slot;
        group.children = members;
        siblings.insert(indices[0], group);
        for (bp, outer, inner) in orders {
            set_order(
                screen,
                &system,
                At::Breakpoint(bp),
                parent.as_deref(),
                Some(outer),
            )?;
            set_order(
                screen,
                &system,
                At::Breakpoint(bp),
                Some(group_id),
                Some(inner),
            )?;
        }
        Ok(())
    })
}

/// Replaces a frame with its children, which keep where they are drawn.
/// Returns the ids of the children, in order.
pub fn ungroup_node(
    project: &mut Project,
    screen_id: &str,
    resolved: &ResolvedScreen,
    node_id: &str,
) -> Result<Vec<String>, EditError> {
    check_editable(node_id)?;
    let system = system_names(project);
    let slots = Slots::of(project);
    with_screen(project, screen_id, |screen| {
        let (parent, at) = locate(&screen.children, node_id, None)
            .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
        let slot = find_ref(&screen.children, node_id).and_then(|n| n.slot.clone());
        // Breakpoints that order the frame's layers, or the frame itself, go
        // on showing them in that order.
        let mut orders = Vec::new();
        for bp in &system {
            let ordered = screen.breakpoints.get(bp).is_some_and(|e| {
                stored_order(e, parent.as_deref()).is_some()
                    || stored_order(e, Some(node_id)).is_some()
            });
            if ordered {
                let mut outer =
                    order_at(screen, &system, At::Breakpoint(bp), parent.as_deref(), true);
                let inner = order_at(screen, &system, At::Breakpoint(bp), Some(node_id), true);
                let i = outer.iter().position(|id| id == node_id);
                let i = i.expect("the frame is among its siblings");
                outer.splice(i..=i, inner);
                orders.push((bp, outer));
            }
        }
        let rect = |id: &str| resolved_rect(resolved, id).unwrap_or_default();
        let around = parent
            .as_deref()
            .and_then(|p| find_ref(&screen.children, p));
        let frame = around
            .and_then(|p| resolved_node(&resolved.children, &slots.frame_id(p, slot.as_deref())));
        let place = |r: Rect| frame.map_or((r.x, r.y), |f| f.place_of(r));
        let parent_layout = around.is_some_and(|p| slots.lays_out(p, slot.as_deref()));
        let siblings = siblings_mut(screen, parent.as_deref());
        if siblings[at].kind != crate::model::NodeType::Frame {
            return Err(EditError::Invalid {
                field: "node".into(),
                reason: format!("`{node_id}` is not a frame"),
            });
        }
        let mut frame = siblings.remove(at);
        let mut children = std::mem::take(&mut frame.children);
        for c in &mut children {
            c.slot = slot.clone();
            if parent_layout {
                c.x = None;
                c.y = None;
                c.absolute = None;
            } else {
                let (x, y) = place(rect(&c.id));
                c.x = Some(NumValue::Num(x.round()));
                c.y = Some(NumValue::Num(y.round()));
            }
        }
        let ids = children.iter().map(|c| c.id.clone()).collect();
        for (i, c) in children.into_iter().enumerate() {
            siblings.insert(at + i, c);
        }
        for overrides in all_overrides(screen) {
            if let Some(fields) = overrides.get_mut(node_id) {
                fields.remove(CHILD_ORDER);
                prune(overrides, node_id);
            }
        }
        for (bp, outer) in orders {
            set_order(
                screen,
                &system,
                At::Breakpoint(bp),
                parent.as_deref(),
                Some(outer),
            )?;
        }
        Ok(ids)
    })
}

/// Moves a node into another frame (`parent`; the top level for `None`), at
/// `index` among the layers there, or at the end. `index` is in the order
/// shown at `breakpoint`, hidden layers included, as for
/// [`reorder_node_at`]; in the frame the node is already in, this is that
/// reorder. `resolved` is the screen's base design: a node the new frame's
/// auto layout places loses `x` and `y`, and any other keeps where it is
/// drawn, with a `fill` size made the size it has, since `fill` only works in
/// auto layout.
///
/// `parent` can also be an instance, to put the node in `slot` of its
/// component, which can be left out when it has only one. `index` is then
/// among the layers in that slot.
///
/// Every breakpoint shares the layer tree, so the move is made in all of
/// them. The node leaves the old frame's breakpoint orders, keeps what else
/// breakpoints change on it, and loses the `x` and `y` they give it, which
/// were measured from the old frame.
#[allow(clippy::too_many_arguments)] // The layer and the place it goes.
pub fn move_into(
    project: &mut Project,
    screen_id: &str,
    resolved: &ResolvedScreen,
    node_id: &str,
    parent: Option<&str>,
    slot: Option<&str>,
    index: Option<usize>,
    breakpoint: Option<&str>,
) -> Result<(), EditError> {
    check_editable(node_id)?;
    if let Some(p) = parent {
        check_editable(p)?;
    }
    if let Some(bp) = breakpoint {
        require_in_system(project, bp)?;
    }
    let loaded = project
        .screens
        .get(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?;
    let (old, _) = locate(&loaded.doc.children, node_id, None)
        .ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
    let from = find_ref(&loaded.doc.children, node_id).and_then(|n| n.slot.clone());
    let slot = choose_slot(project, screen_id, parent, slot)?;
    if old.as_deref() == parent && from == slot {
        let index = Some(index.unwrap_or(usize::MAX));
        return reorder_node_at(project, screen_id, node_id, index, breakpoint);
    }
    let system = system_names(project);
    let slots = Slots::of(project);
    let invalid = |reason: String| EditError::Invalid {
        field: "parent".into(),
        reason,
    };
    with_screen(project, screen_id, |screen| {
        let mut new_layout = false;
        let mut around = None;
        if let Some(p) = parent {
            if p == node_id {
                return Err(invalid(format!("`{p}` cannot go inside itself")));
            }
            let frame = find_ref(&screen.children, p).ok_or_else(|| EditError::NoNode(p.into()))?;
            let node = find_ref(&screen.children, node_id).expect("just located");
            if locate(&node.children, p, None).is_some() {
                return Err(invalid(format!("`{p}` is inside `{node_id}`")));
            }
            new_layout = slots.lays_out(frame, slot.as_deref());
            let frame = slots.frame_id(frame, slot.as_deref());
            around = resolved_node(&resolved.children, &frame);
        }
        let old = old.as_deref();
        let (_, at) = locate(&screen.children, node_id, None).expect("just located");
        let mut node = siblings_mut(screen, old).remove(at);
        node.slot.clone_from(&slot);
        if new_layout && node.absolute != Some(true) {
            node.x = None;
            node.y = None;
        } else if let Some(r) = resolved_rect(resolved, node_id) {
            let (x, y) = around.map_or((r.x, r.y), |f| f.place_of(r));
            node.x = Some(NumValue::Num(x.round()));
            node.y = Some(NumValue::Num(y.round()));
            for (size, v) in [(r.w, &mut node.width), (r.h, &mut node.height)] {
                if matches!(v, Some(NumValue::Ref(s)) if s == FILL) {
                    *v = Some(NumValue::Num(size.round()));
                }
            }
        }

        // The old frame's orders lose the node, and an order may then be the
        // one there already is.
        for entry in screen.breakpoints.values_mut() {
            if let Some(mut order) = stored_order(entry, old) {
                order.retain(|id| id != node_id);
                store_order(entry, old, Some(order));
            }
        }
        leave_state_orders(screen, old, node_id);
        for overrides in all_overrides(screen) {
            if let Some(fields) = overrides.get_mut(node_id) {
                fields.remove("x");
                fields.remove("y");
                prune(overrides, node_id);
            }
        }
        for bp in &system {
            let entry = screen.breakpoints.get(bp);
            if entry.is_some_and(|e| stored_order(e, old).is_some())
                && order_at(screen, &system, At::Breakpoint(bp), old, true)
                    == order_at(screen, &system, At::Breakpoint(bp), old, false)
            {
                let entry = screen.breakpoints.get_mut(bp).expect("just found");
                store_order(entry, old, None);
            }
        }

        // In the base design it goes before the layer it is placed before
        // where it is shown; a breakpoint that orders them differently gets
        // an order with it in that place.
        let ids = child_ids(screen, parent);
        let shown = match breakpoint {
            Some(bp) => order_at(screen, &system, At::Breakpoint(bp), parent, true),
            None => ids.clone(),
        };
        let same = in_slot(&screen.children, parent, slot.as_deref());
        let place = full_index(&shown, same.as_deref(), index);
        let pos = |id: &String| ids.iter().position(|i| i == id).expect("same layers");
        let base_at = match (shown.get(place), shown.last()) {
            (Some(next), _) => pos(next),
            (None, Some(last)) => pos(last) + 1,
            (None, None) => 0,
        };
        siblings_mut(screen, parent).insert(base_at, node);
        if let Some(bp) = breakpoint {
            let mut order = shown;
            order.insert(place, node_id.to_owned());
            set_order(screen, &system, At::Breakpoint(bp), parent, Some(order))?;
        }
        Ok(())
    })
}

// MARK: Tokens

/// The token file a new token at `path` goes into: the file of the existing
/// token sharing the longest group with it, else the project's first token
/// file, else `tokens/tokens.tokens.json`. Absolute. Never a mode's file, as
/// the token would be missing from the other modes, and never one outside the
/// project or in its library, which are read-only.
pub fn token_file_for(project: &Project, path: &str) -> std::path::PathBuf {
    let parts: Vec<&str> = path.split('.').collect();
    let shared = |other: &str| {
        other
            .split('.')
            .zip(&parts[..parts.len().saturating_sub(1)])
            .take_while(|(a, b)| a == *b)
            .count()
    };
    let own = || {
        let every: Box<dyn Iterator<Item = &crate::tokens::Token>> = if project.modes.file.is_some()
        {
            Box::new(project.modes.set_tokens())
        } else {
            Box::new(project.tokens.tokens.values())
        };
        every.filter(|t| project.is_own(&t.file))
    };
    let best = own()
        .map(|t| (shared(&t.path), t))
        .filter(|(n, _)| *n > 0)
        .max_by_key(|(n, _)| *n);
    if let Some((_, token)) = best {
        return token.file.clone();
    }
    if own_resolver(project).is_none()
        && let Some(first) = own_listed(project)
    {
        return first;
    }
    own()
        .map(|t| t.file.clone())
        .min()
        .unwrap_or_else(|| project.root.join("tokens").join("tokens.tokens.json"))
}

/// The resolver file the project's own tokens are listed in, which is not its
/// library's.
fn own_resolver(project: &Project) -> Option<&String> {
    let theirs = project.library.as_ref().is_some_and(|l| l.has_modes);
    project.modes.file.as_ref().filter(|_| !theirs)
}

/// The first token file `screens.json` lists that can be written.
fn own_listed(project: &Project) -> Option<std::path::PathBuf> {
    let listed = project.manifest.tokens.iter();
    let mut files = listed.map(|t| project.root.join(t));
    files.find(|f| project.is_own(f))
}

/// A raw field value as a DTCG token: CSS colors become `color` objects (in
/// the space they were written in, with a hex fallback), numbers become
/// `dimension`s in px, or plain `number`s for opacity.
pub fn token_value_for(field: &str, value: &Json) -> Result<(&'static str, Json), EditError> {
    let invalid = |reason: String| EditError::Invalid {
        field: field.into(),
        reason,
    };
    match value {
        Json::String(s) if token_ref(s).is_some() => {
            Err(invalid(format!("already uses the token `{s}`")))
        }
        Json::String(s) => {
            let c = crate::SpaceColor::parse_css(s)
                .ok_or_else(|| invalid(format!("`{s}` is not a CSS color")))?;
            let round = |v: f64| {
                if v.is_finite() {
                    (v * 10_000.0).round() / 10_000.0
                } else {
                    0.0
                }
            };
            let mut obj = serde_json::Map::new();
            obj.insert("colorSpace".into(), Json::from(c.space.id()));
            obj.insert(
                "components".into(),
                Json::from(c.components.map(round).to_vec()),
            );
            if c.alpha < 1.0 {
                obj.insert("alpha".into(), Json::from(round(c.alpha)));
            }
            let hex = c.to_color().to_hex();
            obj.insert("hex".into(), Json::from(hex[..7].to_owned()));
            Ok(("color", Json::Object(obj)))
        }
        Json::Number(n) => {
            // Whole numbers stay whole in the file (`12`, not `12.0`).
            let n = match n.as_f64() {
                Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => Json::from(f as i64),
                _ => Json::Number(n.clone()),
            };
            if field == "opacity" {
                Ok(("number", n))
            } else {
                Ok(("dimension", serde_json::json!({ "value": n, "unit": "px" })))
            }
        }
        Json::Null => Err(invalid("has no value to make a token from".into())),
        _ => Err(invalid(
            "only a single color or number can become a token".into(),
        )),
    }
}

/// Adds a token to a DTCG file, creating its groups. `$type` is written
/// unless a group already gives the same type. Fails if the path is taken.
pub fn add_token(
    project: &mut Project,
    path: &str,
    kind: &str,
    value: Json,
) -> Result<std::path::PathBuf, EditError> {
    let invalid = |reason: String| EditError::Invalid {
        field: "token".into(),
        reason,
    };
    let parts: Vec<&str> = path.split('.').collect();
    // A group's own token, `color.text.$root`, is the one name with a `$`.
    let named = match parts.split_last() {
        Some((&ROOT, groups)) if !groups.is_empty() => groups,
        _ => &parts[..],
    };
    if named.iter().any(|p| {
        p.trim().is_empty() || p.starts_with('$') || p.contains(['{', '}']) || p.trim() != *p
    }) {
        return Err(invalid(format!(
            "`{path}` is not a token name; use dot-separated parts like `color.brand.primary`"
        )));
    }
    if project.tokens.get(path).is_some() {
        return Err(invalid(format!("the token `{path}` already exists")));
    }
    let prefix = format!("{path}.");
    if project.tokens.tokens.keys().any(|k| k.starts_with(&prefix)) {
        return Err(invalid(format!(
            "`{path}` is already a group of tokens; its own token would be `{path}.{ROOT}`"
        )));
    }
    let file = token_file_for(project, path);
    if own_resolver(project).is_none()
        && !project.manifest.tokens.is_empty()
        && own_listed(project).is_none()
    {
        return Err(invalid(format!(
            "`tokens` in {} lists only files outside the project, which are read-only; list one of the project's own too",
            crate::project::MANIFEST_FILE
        )));
    }
    if let Some(resolver) = own_resolver(project)
        && !project.modes.set_tokens().any(|t| t.file == file)
    {
        return Err(invalid(format!(
            "{resolver} has no set with a token file of the project's own to add it to; add one first"
        )));
    }
    if project
        .modes
        .file
        .as_ref()
        .is_some_and(|r| crate::modes::tidy(&project.root.join(r)) == file)
    {
        return Err(invalid(format!(
            "`{path}` would go among tokens written inside the resolver file; add it there by hand"
        )));
    }
    let mut doc: Json = match std::fs::read_to_string(&file) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| invalid(format!("{}: {e}", file.display())))?
        }
        Err(_) => Json::Object(Default::default()),
    };
    let (last, groups) = parts.split_last().expect("split never yields nothing");
    let (group, inherited) = token_group(&mut doc, groups, path, &file)?;
    let mut token = serde_json::Map::new();
    if inherited.as_deref() != Some(kind) {
        token.insert("$type".into(), Json::from(kind));
    }
    token.insert("$value".into(), value.clone());
    group.insert(last.to_string(), Json::Object(token));
    project.save_token_file(&file, &doc)?;
    // It takes the scopes of the group it lands in.
    let mut written = crate::tokens::TokenSet::default();
    let scopes = written
        .add_document(&doc, &file)
        .ok()
        .and_then(|_| written.tokens.remove(path))
        .and_then(|t| t.scopes);
    let token = crate::tokens::Token {
        path: path.to_owned(),
        kind: Some(kind.to_owned()),
        value,
        description: None,
        scopes,
        inferred: None,
        label: None,
        file: file.clone(),
    };
    project.modes.insert(&token);
    std::sync::Arc::make_mut(&mut project.tokens)
        .tokens
        .insert(path.to_owned(), token);
    Ok(file)
}

/// The group a token goes in, which is made if needed, and the type tokens in
/// it have unless they say otherwise.
fn token_group<'a>(
    doc: &'a mut Json,
    groups: &[&str],
    path: &str,
    file: &std::path::Path,
) -> Result<(&'a mut serde_json::Map<String, Json>, Option<String>), EditError> {
    let invalid = |reason: String| EditError::Invalid {
        field: "token".into(),
        reason,
    };
    let mut group = doc
        .as_object_mut()
        .ok_or_else(|| invalid(format!("{}: top level must be an object", file.display())))?;
    let kind = |group: &serde_json::Map<String, Json>| {
        let kind = group.get("$type").and_then(Json::as_str);
        kind.map(str::to_owned)
    };
    let mut inherited = kind(group);
    for part in groups {
        let entry = group
            .entry(part.to_string())
            .or_insert_with(|| Json::Object(Default::default()));
        group = entry
            .as_object_mut()
            .filter(|o| !o.contains_key("$value"))
            .ok_or_else(|| invalid(format!("`{part}` in `{path}` is a token, not a group")))?;
        inherited = kind(group).or(inherited);
    }
    Ok((group, inherited))
}

/// A layer's stored value for a field, null when it has none, and whether it
/// is the breakpoint's or state's own rather than the base design's.
fn stored_value(
    project: &Project,
    screen_id: &str,
    node_id: &str,
    field: &str,
    at: At,
) -> Result<(bool, Json), EditError> {
    let screen = &project
        .screens
        .get(screen_id)
        .ok_or_else(|| EditError::NoScreen(screen_id.to_owned()))?
        .doc;
    let lookup = |mut v: &Json| {
        for part in field.split('.') {
            v = v.get(part)?;
        }
        Some(v.clone())
    };
    let overrides = match at {
        At::Base => None,
        At::Breakpoint(bp) => screen.breakpoints.get(bp).map(|b| &b.overrides),
        At::State(name) => screen.states.get(name).map(|s| &s.overrides),
    };
    let overridden = overrides.and_then(|o| {
        let fields = o.get(node_id)?;
        lookup(&Json::Object(fields.clone()))
    });
    if let Some(value) = overridden {
        return Ok((true, value));
    }
    let mut nodes = screen.children.clone();
    let node = find(&mut nodes, node_id).ok_or_else(|| EditError::NoNode(node_id.to_owned()))?;
    let value = lookup(&serde_json::to_value(&*node).expect("nodes serialize"));
    Ok((false, value.unwrap_or(Json::Null)))
}

/// Turns a layer's raw value into a new design token and points the field
/// at it. At a breakpoint, a value the breakpoint overrides is promoted
/// there; otherwise the base value is, so every breakpoint uses the token.
/// Returns the token file written.
pub fn promote_to_token<'a>(
    project: &mut Project,
    screen_id: &str,
    node_id: &str,
    field: &str,
    token_path: &str,
    at: impl Into<At<'a>>,
) -> Result<std::path::PathBuf, EditError> {
    check_editable(node_id)?;
    let at = at.into();
    let (own, value) = stored_value(project, screen_id, node_id, field, at)?;
    let at = if own { at } else { At::Base };
    let (kind, token) = token_value_for(field, &value)?;
    let file = add_token(project, token_path, kind, token)?;
    set_field_at(
        project,
        screen_id,
        node_id,
        field,
        Json::from(format!("{{{token_path}}}")),
        at,
    )?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::resolve_screen;
    use serde_json::json;

    fn project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("screens.json"),
            json!({ "format": "screens/0", "name": "T" }).to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("screens")).unwrap();
        let screen = json!({ "format": "screens/0", "id": "s", "name": "S", "width": 400, "height": 400, "children": [
            { "id": "box", "type": "rect", "x": 10, "y": 10, "width": 100, "height": 100, "fill": "#ff0000" },
            { "id": "stack", "type": "frame", "x": 200, "y": 0, "width": 100, "layout": { "direction": "column" }, "children": [
                { "id": "a", "type": "rect", "width": 100, "height": 50 }
            ] }
        ] });
        std::fs::write(root.join("screens/s.json"), screen.to_string()).unwrap();
        let p = Project::open(root).unwrap();
        (dir, p)
    }

    #[test]
    fn hit_test_finds_topmost() {
        let (_d, p) = project();
        let (s, _) = resolve_screen(&p, "s").unwrap();
        assert_eq!(hit_test(&s, 50.0, 50.0, PATH_SLACK).as_deref(), Some("box"));
        assert_eq!(hit_test(&s, 250.0, 25.0, PATH_SLACK).as_deref(), Some("a"));
        assert_eq!(hit_test(&s, 390.0, 390.0, PATH_SLACK), None);
        assert_eq!(editable_id("btn/label"), "btn");
    }

    #[test]
    fn move_saves_canonical_file() {
        let (_d, mut p) = project();
        move_node(&mut p, "s", "box", 5.4, -3.0).unwrap();
        let reopened = Project::open(&p.root).unwrap();
        let node = &reopened.screens["s"].doc.children[0];
        assert_eq!(
            (node.x.clone(), node.y.clone()),
            (Some(NumValue::Num(15.0)), Some(NumValue::Num(7.0)))
        );
        let text = std::fs::read_to_string(p.root.join("screens/s.json")).unwrap();
        assert!(text.ends_with("}\n") && text.contains("\n  \"id\": \"s\""));
        assert!(matches!(
            move_node(&mut p, "s", "a", 1.0, 0.0),
            Err(EditError::InLayout(_))
        ));
    }

    #[test]
    fn set_field_validates_and_supports_paths() {
        let (_d, mut p) = project();
        set_field(&mut p, "s", "box", "fill", json!("{color.brand}")).unwrap();
        set_field(&mut p, "s", "box", "a11y.label", json!("Red box")).unwrap();
        let node = &p.screens["s"].doc.children[0];
        assert_eq!(node.fill.as_ref().unwrap().0, "{color.brand}");
        assert_eq!(
            node.a11y.as_ref().unwrap().label.as_deref(),
            Some("Red box")
        );
        assert!(set_field(&mut p, "s", "box", "colour", json!("red")).is_err());
        assert!(set_field(&mut p, "s", "box", "fill", json!("{oops")).is_err());
        set_field(&mut p, "s", "box", "fill", Json::Null).unwrap();
        assert!(p.screens["s"].doc.children[0].fill.is_none());
    }

    #[test]
    fn insert_remove_and_write() {
        let (_d, mut p) = project();
        let node: Node = serde_json::from_value(
            json!({ "id": "b", "type": "rect", "width": 100, "height": 20 }),
        )
        .unwrap();
        insert_node(&mut p, "s", Some("stack"), Some(0), node.clone()).unwrap();
        assert_eq!(p.screens["s"].doc.children[1].children[0].id, "b");
        assert!(
            insert_node(&mut p, "s", None, None, node).is_err(),
            "duplicate id"
        );
        remove_node(&mut p, "s", "stack").unwrap();
        assert_eq!(p.screens["s"].doc.children.len(), 1);

        let mut screen = p.screens["s"].doc.clone();
        screen.id = "copy".into();
        write_screen(&mut p, screen).unwrap();
        assert!(Project::open(&p.root).unwrap().screens.contains_key("copy"));
    }

    #[test]
    fn reorder_moves_among_siblings() {
        let (_d, mut p) = project();
        reorder_node(&mut p, "s", "box", 9).unwrap();
        let ids: Vec<_> = p.screens["s"]
            .doc
            .children
            .iter()
            .map(|n| n.id.clone())
            .collect();
        assert_eq!(ids, ["stack", "box"]);
        reorder_node(&mut p, "s", "box", 0).unwrap();
        assert_eq!(p.screens["s"].doc.children[0].id, "box");
        assert!(reorder_node(&mut p, "s", "nope", 0).is_err());
    }

    #[test]
    fn group_and_ungroup_keep_positions() {
        let (_d, mut p) = project();
        let (before, _) = resolve_screen(&p, "s").unwrap();
        let ids = ["box".to_owned(), "stack".to_owned()];
        group_nodes(&mut p, "s", &before, &ids, "g", None).unwrap();
        let doc = &p.screens["s"].doc;
        assert_eq!(doc.children.len(), 1);
        let g = &doc.children[0];
        assert_eq!((g.id.as_str(), g.children.len()), ("g", 2));
        assert_eq!(
            (g.x.clone(), g.y.clone()),
            (Some(NumValue::Num(10.0)), Some(NumValue::Num(0.0)))
        );
        let (grouped, _) = resolve_screen(&p, "s").unwrap();
        for id in ["box", "stack", "a"] {
            assert_eq!(
                resolved_rect(&grouped, id),
                resolved_rect(&before, id),
                "{id}"
            );
        }
        assert!(
            group_nodes(&mut p, "s", &grouped, &["box".to_owned()], "g", None).is_err(),
            "id in use"
        );
        assert!(
            group_nodes(
                &mut p,
                "s",
                &grouped,
                &["box".to_owned(), "a".to_owned()],
                "h",
                None
            )
            .is_err(),
            "different parents"
        );

        let out = ungroup_node(&mut p, "s", &grouped, "g").unwrap();
        assert_eq!(out, ["box", "stack"]);
        let (after, _) = resolve_screen(&p, "s").unwrap();
        for id in ["box", "stack", "a"] {
            assert_eq!(
                resolved_rect(&after, id),
                resolved_rect(&before, id),
                "{id}"
            );
        }
        assert!(
            ungroup_node(&mut p, "s", &after, "box").is_err(),
            "not a frame"
        );
    }

    #[test]
    fn group_inside_auto_layout_is_placed_by_it() {
        let (_d, mut p) = project();
        let (before, _) = resolve_screen(&p, "s").unwrap();
        group_nodes(&mut p, "s", &before, &["a".to_owned()], "g", None).unwrap();
        let g = &p.screens["s"].doc.children[1].children[0];
        assert_eq!((g.id.as_str(), g.x.clone()), ("g", None));
        let (after, _) = resolve_screen(&p, "s").unwrap();
        assert_eq!(resolved_rect(&after, "a"), resolved_rect(&before, "a"));
    }
}
