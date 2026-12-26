//! The JSON command set. Each request is `{"cmd": "...", ...}`; each reply is
//! `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.

use crate::app_state::{self, WindowState};
use crate::outside::Outside;
use screens_core::Diagnostic;
use screens_core::a11y::{accessibility_tree, check_screen_in};
use screens_core::agents::{Harness, agent_setup};
use screens_core::breakpoints::{BreakpointError, screen_at, screen_in_state, system_breakpoints};
use screens_core::component_states;
use screens_core::design_system;
use screens_core::diff::LayerState;
use screens_core::display::display_list;
use screens_core::edit::{self, At};
use screens_core::git::local::{self, History};
use screens_core::git::{
    Change as FileDiff, GitError, MergeMethod, NewPull, Pulls, Repo, Resolution, Verdict,
};
use screens_core::import::{self, Replace};
use screens_core::library::{self, library_files, library_folder};
use screens_core::model::{Area, Modes, Node, NumValue, Screen, Severity};
use screens_core::part;
use screens_core::path::{BooleanOp, PathData, PathEdit, Point, Subpath};
use screens_core::project::{DESIGN_DIRS, Loaded, Project, rel};
use screens_core::resolve::{ResolvedNode, ResolvedScreen, View, resolve_view, text_scale};
use screens_core::review::{Committed, Place, Review, Which};
use screens_core::setup::{self, Choices, Platform, SetupError};
use screens_core::states::{self, DEFAULT_STATE};
use screens_core::svg;
use screens_core::tokens::TokenSet;
use screens_core::usages::{At as UsedAt, component_usages, preview_component, preview_use};
use screens_core::validate::{
    check_promotion, check_scaled_text, check_text_fit, validate_component,
    validate_project_in_source, validate_project_with, validate_screen_in_source,
    validate_screen_with, validate_sections,
};
use screens_render::canvas::{Frame, ScreenCache};
use screens_render::export::{ExportOptions, export};
use screens_render::{RenderOptions, Renderer, SkiaRasterRenderer};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Two commits being compared: the sides of a conflicting pull, or a pull
/// request's start and end.
struct TwoCommits {
    before: Committed,
    after: Committed,
    changes: Vec<FileDiff>,
    /// Changed files in the repo that are not in the project.
    others: usize,
}

/// One undo step: every file it wrote, as they were before and after.
/// `None` means the file did not exist.
struct Change {
    /// Unique in the session.
    id: u64,
    files: Vec<FileChange>,
    /// Made outside the app (an agent, the CLI, git) and picked up from disk.
    outside: bool,
}

impl Change {
    /// What undo and redo replies tell apps about this step, so they can say
    /// what was undone.
    fn describe(&self, root: &Path) -> Json {
        let files: Vec<String> = self.files.iter().map(|f| relative(&f.path, root)).collect();
        json!({ "outside": self.outside, "files": files })
    }
}

struct FileChange {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

/// A file as replies name it.
fn relative(path: &Path, root: &Path) -> String {
    let path = path.strip_prefix(root).unwrap_or(path);
    path.to_string_lossy().replace('\\', "/")
}

fn restore(path: &Path, bytes: &Option<Vec<u8>>) -> std::io::Result<()> {
    match bytes {
        Some(b) => std::fs::write(path, b),
        None if path.exists() => std::fs::remove_file(path),
        None => Ok(()),
    }
}

const MAX_UNDO: usize = 200;

/// The errors a refused edit lists. One token file can add hundreds.
const MAX_LISTED: usize = 50;

/// Commands that leave a preview in place: reads, and the polling for
/// outside changes (which drops the preview itself when there is one).
const PREVIEW_KEEPS: &[&str] = &[
    "preview",
    "path",
    "export_svg",
    "project",
    "screen",
    "fonts",
    "font_styles",
    "validate",
    "a11y",
    "hit",
    "board",
    "all_screens",
    "breakpoints",
    "tokens",
    "strings",
    "snap",
    "spacing",
    "render",
    "export",
    "reload_if_changed",
    "hold_files",
    "release_files",
    "outside_changes",
    "outside_layers",
    "close_outside",
    "git_status",
    "git_prepare",
    "git_choose",
    "git_told_synced",
    "git_diff",
    "git_screens",
    "git_compare",
    "git_render",
    "git_branches",
    "publish_state",
    "app_state",
];

/// Commands that show or change one state of a screen (`state`). The others
/// refuse it, so an edit meant for one state never changes them all.
const TAKES_STATE: &[&str] = &[
    "screen",
    "preview",
    "a11y",
    "hit",
    "path",
    "spacing",
    "render",
    "export",
    "export_svg",
    "export_png",
    "move",
    "set",
    "set_mode",
    "add_node",
    "remove_node",
    "reorder_node",
    "add_auto_layout",
    "promote_to_token",
    "extract_strings",
    "add_path",
    "edit_path",
    "import_svg",
    "outside_layers",
    "git_compare",
    "git_render",
    "publish_state",
];

/// The state, if the screen has a look of its own for it.
fn designed<'a>(project: &Project, screen: &str, state: Option<&'a str>) -> Option<&'a str> {
    let states = &project.screen(screen)?.doc.states;
    state.filter(|s| states.get(*s).is_some_and(|s| !s.overrides.is_empty()))
}

/// What a git command run apart from the session did to the project's files.
#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Landed {
    /// Put changes back: one undo step, which the person knows about.
    Edit,
    /// Went to another commit; see [`Session::keep_steps`].
    Commit,
}

/// Runs a git command that can take many seconds without the app's session,
/// so on any thread while the app goes on using it: those that use the network
/// (a push or fetch, or a `pr_` command through `gh`), and the others, which
/// wait for the disk. Those that change the project's files are for between
/// `hold_files` and `release_files`.
pub fn remote_command(root: &Path, request: &Json) -> Json {
    if let Some(reply) = setup_command(root, request) {
        return reply;
    }
    let backups = || app_state::default_state_dir().map(|d| backups_beside(&d));
    let reply = match request["cmd"].as_str() {
        Some("agents") => Ok(json!({ "agents": Harness::ALL.map(Harness::info) })),
        Some("agent_setup") => agent_setup_reply(root, request),
        Some("git_status") => status_reply(root, backups().as_deref()),
        Some("git_prepare") => prepare_reply(root),
        Some("git_branches") => branches_reply(root),
        // Compares the project as it is on disk, in a session of its own.
        Some("git_screens") => Session::open(root).and_then(|mut s| s.dispatch(request)),
        Some("git_choose") => choose_reply(root, backups(), request),
        Some("git_told_synced") => told_synced_reply(root),
        Some("git_commit") => commit_reply(root, request),
        Some("git_discard") => discard_reply(root, request),
        Some("git_switch") => switch_reply(root, request),
        Some("git_create_branch") => create_branch_reply(root, request),
        Some("git_pull") => pull_reply(root, request),
        _ => Repo::open(root)
            .and_then(|repo| remote_reply(&repo, request))
            .map_err(|e| e.to_string()),
    };
    match reply {
        Ok(mut reply) => {
            reply["ok"] = json!(true);
            reply
        }
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

/// How to connect an agent to the project, with what to paste as the `text` of
/// each step. Only for a person to read and copy: it writes nothing, and nothing
/// here may write an agent's config.
fn agent_setup_reply(root: &Path, request: &Json) -> Result<Json, String> {
    let agent = request["agent"].as_str().ok_or("missing field `agent`")?;
    let team = request["team"].as_bool().unwrap_or(false);
    let harness = Harness::parse(agent).map_err(|e| e.to_string())?;
    let setup = agent_setup(harness, root, team).map_err(|e| e.to_string())?;
    let mut reply = json!(setup);
    for (i, step) in setup.steps.iter().enumerate() {
        reply["steps"][i]["text"] = json!(step.text());
    }
    Ok(reply)
}

/// The steps of setting up a project, before there is one to open. `root` is
/// the folder to look for an app in. None for other commands.
fn setup_command(root: &Path, request: &Json) -> Option<Json> {
    fn read<T: serde::de::DeserializeOwned>(
        request: &Json,
        field: &'static str,
    ) -> Result<T, SetupError> {
        serde_json::from_value(request[field].clone()).map_err(|e| SetupError::Invalid {
            field,
            reason: e.to_string(),
        })
    }
    let reply = match request["cmd"].as_str()? {
        "setup_suggest" => (|| {
            let found = setup::scan(root)?;
            let suggestion = match (&request["answers"], &request["choices"]) {
                (Json::Null, Json::Null) => {
                    setup::suggest_in_default_folder(&found, &Choices::default())?
                }
                (Json::Null, _) => {
                    setup::suggest_in_default_folder(&found, &read(request, "choices")?)?
                }
                _ => setup::plan(&found, &read(request, "answers")?)?,
            };
            Ok(json!({ "found": found, "suggestion": suggestion }))
        })(),
        "setup_place" => (|| {
            let name: String = read(request, "name")?;
            let parent = match request["parent"].as_str() {
                Some(parent) => PathBuf::from(parent),
                None => setup::default_parent(root),
            };
            let folder = setup::folder_in(&parent, &name);
            Ok(json!({
                "folder": folder,
                "inTheWay": setup::in_the_way(&folder),
                "codeRoot": setup::code_root(root, &folder),
            }))
        })(),
        "setup_create" => (|| {
            let setup = match request["answers"] {
                Json::Null => read(request, "setup")?,
                _ => setup::plan(&setup::scan(root)?, &read(request, "answers")?)?.setup,
            };
            let created = setup::create_with(&setup, &SkiaRasterRenderer::new())?;
            Ok(json!(created))
        })(),
        _ => return None,
    };
    Some(match reply {
        Ok(mut reply) => {
            reply["ok"] = json!(true);
            reply
        }
        Err(e) => {
            let (field, message) = match &e {
                SetupError::Invalid { field, reason } => (Some(*field), reason.clone()),
                SetupError::InTheWay { .. } => (Some("folder"), e.to_string()),
                _ => (None, e.to_string()),
            };
            json!({ "ok": false, "error": message, "field": field })
        }
    })
}

/// The project folder's git state. `repo` is false when the project is not in
/// a repo; `error` says why git could not run.
fn status_reply(root: &Path, backups: Option<&Path>) -> Result<Json, String> {
    match Repo::open(root).and_then(|r| r.status()) {
        Ok(status) => {
            let mut reply = serde_json::to_value(status).map_err(|e| e.to_string())?;
            reply["repo"] = json!(true);
            let history = local::history(root, backups).map_err(|e| e.to_string())?;
            reply["history"] = json!(history);
            Ok(reply)
        }
        Err(GitError::NotARepo) => Ok(json!({ "repo": false })),
        Err(e) => Ok(json!({ "repo": false, "error": e.to_string() })),
    }
}

/// Gives a project outside any repository one of its own.
fn prepare_reply(root: &Path) -> Result<Json, String> {
    let created = local::prepare(root).map_err(|e| e.to_string())?;
    Ok(json!({ "created": created }))
}

/// Branches to switch to, most recently committed to first.
fn branches_reply(root: &Path) -> Result<Json, String> {
    let branches = Repo::open(root).and_then(|r| r.branches());
    let branches = branches.map_err(|e| e.to_string())?;
    Ok(json!({ "branches": branches }))
}

fn text<'a>(request: &'a Json, key: &str) -> Result<&'a str, String> {
    let value = request.get(key).and_then(Json::as_str);
    value.ok_or_else(|| format!("missing string `{key}`"))
}

/// Which repository a project with local history uses; see `git_choose`.
fn choose_reply(root: &Path, backups: Option<PathBuf>, request: &Json) -> Result<Json, String> {
    let backups = || {
        backups
            .as_deref()
            .ok_or("there is no folder to keep the history in")
    };
    let backup = match text(request, "choice")? {
        "switch" => {
            Some(local::switch_to_surrounding(root, backups()?).map_err(|e| e.to_string())?)
        }
        "restore" => {
            local::restore(root, backups()?).map_err(|e| e.to_string())?;
            None
        }
        other => {
            let choice = serde_json::from_value(json!(other))
                .map_err(|_| format!("unknown choice `{other}`"))?;
            local::remember(root, choice).map_err(|e| e.to_string())?;
            None
        }
    };
    Ok(json!({ "backup": backup }))
}

/// The person has seen that a sync service has the project.
fn told_synced_reply(root: &Path) -> Result<Json, String> {
    local::remember_told(root).map_err(|e| e.to_string())?;
    Ok(json!({}))
}

fn commit_reply(root: &Path, request: &Json) -> Result<Json, String> {
    let message = text(request, "message")?;
    let commit = Repo::open(root).and_then(|r| r.commit(message));
    Ok(json!({ "commit": commit.map_err(|e| e.to_string())? }))
}

fn discard_reply(root: &Path, request: &Json) -> Result<Json, String> {
    let paths: Option<Vec<String>> = match request.get("paths") {
        None | Some(Json::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|_| "`paths` must be a list of file paths")?,
        ),
    };
    let discarded = Repo::open(root).and_then(|r| r.discard(paths.as_deref()));
    Ok(json!({ "discarded": discarded.map_err(|e| e.to_string())? }))
}

fn switch_reply(root: &Path, request: &Json) -> Result<Json, String> {
    let branch = text(request, "branch")?;
    let branch = Repo::open(root).and_then(|r| r.switch(branch));
    Ok(json!({ "branch": branch.map_err(|e| e.to_string())? }))
}

fn create_branch_reply(root: &Path, request: &Json) -> Result<Json, String> {
    let branch = text(request, "branch")?.trim();
    let created = Repo::open(root).and_then(|r| r.create_branch(branch));
    created.map_err(|e| e.to_string())?;
    Ok(json!({ "branch": branch }))
}

/// Merges what was fetched; see `git_pull`.
fn pull_reply(root: &Path, request: &Json) -> Result<Json, String> {
    let repo = Repo::open(root).map_err(|e| e.to_string())?;
    let pulled = match request.get("resolve") {
        None => repo.pull_fetched(),
        Some(picks) => {
            let picks: Resolution =
                serde_json::from_value(picks.clone()).map_err(|e| format!("`resolve`: {e}"))?;
            repo.pull_resolved(&picks)
        }
    };
    if let Err(GitError::PullConflict { upstream, .. }) = pulled {
        let conflicts = repo.conflicts().map_err(|e| e.to_string())?;
        return Ok(json!({ "upstream": upstream, "commits": 0, "conflicts": conflicts }));
    }
    serde_json::to_value(pulled.map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Where a project's local history goes when it switches to the repository
/// around it: beside the app state.
fn backups_beside(state_dir: &Path) -> PathBuf {
    state_dir.with_file_name(match cfg!(target_os = "macos") {
        true => "History Backups",
        false => "history-backups",
    })
}

fn remote_reply(repo: &Repo, request: &Json) -> Result<Json, GitError> {
    fn read<T: serde::de::DeserializeOwned>(value: &Json, what: &str) -> Result<T, GitError> {
        serde_json::from_value(value.clone())
            .map_err(|e| GitError::Failed(format!("`{what}`: {e}")))
    }
    let pulls = Pulls::new(repo);
    let number = || read::<u64>(&request["number"], "number");
    let head = || read::<String>(&request["head"], "head");
    match request["cmd"].as_str() {
        Some("git_push") => repo.push().map(|p| json!(p)),
        Some("git_fetch") => repo.fetch().map(|branch| json!({ "branch": branch })),
        // The open pull requests, or why there are none to read.
        Some("pr_list") => pulls.list().map(|p| json!(p)),
        // One pull request with its commits, to look at with `commits`.
        Some("pr_fetch") => pulls.fetch(number()?).map(|p| json!(p)),
        // Pushes the current branch first.
        Some("pr_create") => {
            let new: NewPull = read(request, "pr_create")?;
            pulls.create(&new).map(|url| json!({ "url": url }))
        }
        // `head` is the commit the person looked at.
        Some("pr_review") => {
            let verdict: Verdict = read(&request["verdict"], "verdict")?;
            let body = request["body"].as_str().unwrap_or_default();
            pulls.review(number()?, &head()?, verdict, body)?;
            Ok(json!({}))
        }
        Some("pr_merge") => {
            let method: MergeMethod = read(&request["method"], "method")?;
            let result = pulls.merge(number()?, &head()?, method)?;
            Ok(json!({ "result": result }))
        }
        _ => Err(GitError::Failed("unknown command".into())),
    }
}

/// What an edit can add errors to, so what is checked before and after it.
#[derive(Clone, Copy)]
enum Reach<'a> {
    Screen(&'a str),
    Sections,
    Project,
}

/// The errors on one screen of `project`, which writes may not add.
fn errors_in(project: &Project, screen: &str, fonts: &SkiaRasterRenderer) -> Vec<Diagnostic> {
    if !project.screens.contains_key(screen) {
        return Vec::new();
    }
    validate_screen_in_source(project, screen, fonts)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect()
}

/// An optional object of a request, by string id.
fn by_id<T: serde::de::DeserializeOwned + Default>(req: &Json, field: &str) -> Result<T, String> {
    match req.get(field).filter(|v| !v.is_null()) {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| format!("`{field}`: {e}")),
        None => Ok(T::default()),
    }
}

/// The fields of a request that are given, null included.
fn given_fields(req: &Json, fields: &[&str]) -> serde_json::Map<String, Json> {
    let given = fields
        .iter()
        .filter_map(|f| Some((f.to_string(), req.get(f)?.clone())));
    given.collect()
}

/// What a request says to change in a section.
fn section_change(req: &Json) -> Result<edit::SectionChange, String> {
    serde_json::from_value(req.clone()).map_err(|e| format!("invalid section: {e}"))
}

/// A stored node by id, with its parent's id (`None` at the top level).
fn find_node<'a>(
    nodes: &'a [Node],
    id: &str,
    parent: Option<&'a str>,
) -> Option<(&'a Node, Option<&'a str>)> {
    for n in nodes {
        if n.id == id {
            return Some((n, parent));
        }
        if let Some(found) = find_node(&n.children, id, Some(&n.id)) {
            return Some(found);
        }
    }
    None
}

/// The slot a request puts a layer in, when its `parent` is an instance.
fn slot_in(req: &Json) -> Result<Option<&str>, String> {
    match req.get("slot") {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(slot)) => Ok(Some(slot)),
        Some(_) => Err("`slot` must be the name of a slot".into()),
    }
}

/// A layer as shown on a resolved screen.
fn shown_layer<'a>(screen: &'a ResolvedScreen, id: &str) -> Result<&'a ResolvedNode, String> {
    screen
        .walk()
        .into_iter()
        .find(|(n, _)| n.id == id)
        .map(|(n, _)| n)
        .ok_or_else(|| format!("no layer `{id}` is shown on `{}`", screen.id))
}

/// A request's `modes` as written, not yet checked against the design system.
fn modes_as_typed(modes: Option<&Json>) -> Result<Modes, String> {
    match modes {
        None | Some(Json::Null) => Ok(Modes::new()),
        Some(m) => serde_json::from_value(m.clone())
            .map_err(|_| "`modes` must map collection names to mode names".into()),
    }
}

fn path_edits(req: &Json) -> Result<Vec<PathEdit>, String> {
    serde_json::from_value(req.get("edits").cloned().unwrap_or(Json::Null))
        .map_err(|e| format!("invalid `edits`: {e}"))
}

/// The shape `add_path` draws, in screen points: path data (`d`), anchors
/// (`subpaths`), or the `points` of a freehand stroke to fit curves to.
fn drawn_path(req: &Json) -> Result<PathData, String> {
    if let Some(d) = req.get("d").and_then(Json::as_str) {
        return PathData::parse(d).map_err(|e| format!("invalid `d`: {e}"));
    }
    if let Some(subpaths) = req.get("subpaths") {
        let subpaths: Vec<Subpath> = serde_json::from_value(subpaths.clone())
            .map_err(|e| format!("invalid `subpaths`: {e}"))?;
        return Ok(PathData { subpaths });
    }
    let points: Vec<Point> =
        serde_json::from_value(req.get("points").cloned().unwrap_or(Json::Null))
            .map_err(|_| "give the shape as `d`, `subpaths` or `points`")?;
    let tolerance = req.get("tolerance").and_then(Json::as_f64).unwrap_or(2.0);
    let closed = req.get("closed").and_then(Json::as_bool).unwrap_or(false);
    Ok(PathData::from_freehand(&points, tolerance, closed))
}

/// Space between frames when every breakpoint is shown at once, in points.
pub const BOARD_GAP: f64 = 120.0;

/// Where one layout of a screen sits when all are shown side by side.
#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BoardFrame {
    /// `None` for the base design.
    pub breakpoint: Option<String>,
    /// Where the breakpoint starts, from the design system.
    pub min_width: Option<f64>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What a canvas draws.
#[derive(Clone, Copy, Debug)]
pub enum Shown<'a> {
    /// A screen at a breakpoint, or its base design for `None`, and in a state,
    /// or its normal design.
    Screen(&'a str, Option<&'a str>, Option<&'a str>),
    /// Every layout of a screen in a state, placed as [`Session::board`] says.
    AllBreakpoints(&'a str, Option<&'a str>),
    /// The base design of every screen, placed as `Project::all_screens` says.
    AllScreens,
}

pub struct Session {
    pub project: Project,
    pub fonts: SkiaRasterRenderer,
    /// The project's files as last listed; see [`project_files`].
    seen: Vec<Stamp>,
    /// Files changed outside the app, and an app is reading them on another
    /// thread ([`Reading`]). Until [`Session::take`], edits leave those files
    /// alone and nothing else is read.
    waiting: bool,
    /// Git is working on the project's files on another thread
    /// (`hold_files`), so nothing here changes or reads them.
    held: bool,
    /// What git did to the files, until they have been read.
    landed: Option<Landed>,
    /// Every project file as this session last saw it, so a change made
    /// outside the app can be recorded as an undo step.
    known: Vec<(PathBuf, Vec<u8>)>,
    /// Why the last edit was refused, for apps to show in their own words.
    rejected: Vec<Diagnostic>,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// The id for the next undo step.
    next_step: u64,
    /// An outside change picked up since `reload_if_changed` last replied, as
    /// when a write found it first. Null when no design file changed.
    unreported: Option<Json>,
    /// Whether to keep what `outside_changes` needs, which is another copy of
    /// the project. An MCP server has no one to show it to.
    tracking: bool,
    /// Whether the reply to an edit checks the fit in every language. The Mac
    /// app shows only the language in view, so it needn't wait for the others.
    every_language: bool,
    /// The outside changes a person may not have seen yet, as one group.
    outside: Option<Outside>,
    /// A change shown on the canvas while a person is still typing or
    /// dragging, not yet written. Any write, undo or outside change drops it.
    preview: Option<Project>,
    /// Where app windows share what they show with agents; see `app_state`.
    state_dir: Option<PathBuf>,
    /// What this window last shared, once it has shared anything.
    window: Option<WindowState>,
    /// The project as of the last commit, once a review has needed it.
    committed: Option<Committed>,
    /// The last two commits compared.
    two_commits: Option<TwoCommits>,
    /// The last `git_screens` reply and the state it is for (see
    /// `review_state`), since apps ask again whenever something may have
    /// changed and comparing every screen takes a while.
    reviewed: Option<(u64, Json)>,
    /// What the canvas has drawn.
    drawn: ScreenCache,
    /// Another number after each command, as it may have changed the project.
    version: u64,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let (Some(dir), Some(w)) = (&self.state_dir, &self.window) {
            app_state::remove(dir, &w.project, &w.window);
        }
    }
}

impl Session {
    pub fn open(path: &Path) -> Result<Session, String> {
        // Listed before they are read, which can take long: a file that changes
        // meanwhile is then found by the next `reload_if_changed`.
        let seen = project_files(path, library_folder(path).as_deref());
        let project = Project::open(path).map_err(|e| e.to_string())?;
        let known = snapshot(&project.root, &seen, &[], &[]);
        let fonts = SkiaRasterRenderer::for_project(&project.root);
        Ok(Session {
            project,
            fonts,
            seen,
            waiting: false,
            held: false,
            landed: None,
            known,
            rejected: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            next_step: 1,
            unreported: None,
            tracking: false,
            every_language: false,
            outside: None,
            preview: None,
            state_dir: app_state::default_state_dir(),
            window: None,
            committed: None,
            two_commits: None,
            reviewed: None,
            drawn: ScreenCache::default(),
            version: 0,
        })
    }

    /// Has the reply to an edit say what doesn't fit in every language.
    pub fn check_every_language(&mut self) {
        self.every_language = true;
    }

    /// Shares app state through another folder than the per-user one (tests).
    pub fn set_state_dir(&mut self, dir: Option<PathBuf>) {
        self.state_dir = dir;
    }

    /// The project as shown: with the edit being previewed, if there is one.
    pub fn shown(&self) -> &Project {
        self.preview.as_ref().unwrap_or(&self.project)
    }

    /// A screen resolved at a breakpoint, or its base design for `None`, and in
    /// a state, or its normal one, as shown. `modes` previews other token modes than the screen's; see
    /// [`Session::preview_modes`]. `locale` is a language to show it in, from
    /// [`Session::preview_locale`].
    pub fn resolve(
        &self,
        screen: &str,
        breakpoint: Option<&str>,
        state: Option<&str>,
        modes: &Modes,
        locale: Option<&str>,
    ) -> Result<(ResolvedScreen, Vec<screens_core::Diagnostic>), String> {
        let view = View {
            breakpoint,
            state,
            modes: modes.clone(),
            locale,
            ..View::default()
        };
        resolve_view(self.shown(), screen, &view, &self.fonts).map_err(|e| e.to_string())
    }

    /// The screen an edit starts from. A state it gives its first look to
    /// still looks like the normal design.
    /// `bp` is the breakpoint a state is shown at, if any.
    fn resolve_for_edit(
        &self,
        screen: &str,
        at: At,
        bp: Option<&str>,
        locale: Option<&str>,
    ) -> Result<ResolvedScreen, String> {
        let (breakpoint, state) = match at {
            At::Base => (None, None),
            At::Breakpoint(name) => (Some(name), None),
            At::State(name) => match screen_in_state(self.shown(), screen, bp, Some(name)) {
                Err(BreakpointError::NoState { .. } | BreakpointError::NotDesigned(_)) => {
                    (bp, None)
                }
                _ => (bp, Some(name)),
            },
        };
        let (resolved, _) = self.resolve(screen, breakpoint, state, &Modes::new(), locale)?;
        Ok(resolved)
    }

    /// Reads a request's `locale`, such as `de`: a language to show a screen
    /// in. Like `modes`, it is never written.
    pub fn preview_locale(&self, locale: Option<&Json>) -> Result<Option<String>, String> {
        match locale {
            None | Some(Json::Null) => Ok(None),
            Some(Json::String(l)) => self.shown().strings.locale(l).map(Some),
            Some(_) => Err("`locale` must be a language tag, such as `de`".into()),
        }
    }

    /// Reads a request's `modes`, such as `{ "color-mode": "dark" }`: token
    /// modes to show a screen in. It is a way of looking, never written.
    pub fn preview_modes(&self, modes: Option<&Json>) -> Result<Modes, String> {
        self.shown().modes.named(&modes_as_typed(modes)?)
    }

    /// Everything the canvas and inspector need to show one screen, as shown.
    fn screen_reply(
        &self,
        id: &str,
        bp: Option<&str>,
        state: Option<&str>,
        modes: &Modes,
        locale: Option<&str>,
    ) -> Result<Json, String> {
        let (resolved, _) = self.resolve(id, bp, state, modes, locale)?;
        // At a breakpoint or in a state, the document shows every field as it is
        // there, so inspectors show the values a person sees.
        let (at, _) = screen_in_state(self.shown(), id, bp, state).map_err(|e| e.to_string())?;
        let overrides = match (&at.state, bp) {
            (Some(name), _) => at.screen.states.get(name).map(|s| &s.overrides),
            (None, bp) => bp.and_then(|b| Some(&at.screen.breakpoints.get(b)?.overrides)),
        };
        let overrides = overrides.map_or(json!({}), |o| json!(o));
        // This runs for every key typed, so other languages wait for `validate`.
        let diagnostics = validate_screen_in_source(self.shown(), id, &self.fonts);
        let text_problems = check_text_fit(&resolved, &self.fonts);
        let mut reply = json!({
            "screen": resolved,
            "document": at.screen,
            "breakpoint": at.breakpoint,
            "state": at.state,
            // How far each state has got, the suggested ones included.
            "states": states::progress(&at.screen),
            "overrides": overrides,
            "readingOrder": accessibility_tree(&resolved),
            "diagnostics": diagnostics,
            // Text that doesn't fit as it is shown here. `diagnostics` is
            // about every layout, but only in the source language.
            "textProblems": text_problems,
        });
        self.add_area(id, &mut reply);
        Ok(reply)
    }

    /// What the designer is looking at in the app, for agents: the screen,
    /// breakpoint and selected layers of the window they used last, with each
    /// layer resolved (position and size after auto layout) and as stored at
    /// that breakpoint. `running: false` when no app window has the project
    /// open, which is not an error.
    pub fn app_state_reply(&self) -> Json {
        let windows = self
            .state_dir
            .as_deref()
            .map(|d| app_state::read(d, &self.project.root))
            .unwrap_or_default();
        let Some(front) = windows.first() else {
            return json!({
                "running": false,
                "message": "The Screens app has no window open on this project, so nothing is selected.",
            });
        };
        let mut reply = json!({
            "running": true,
            "windows": windows.len(),
            "screen": Json::Null,
            "breakpoint": front.breakpoint,
            "state": front.state,
            "showingAllBreakpoints": front.show_all,
            "selection": [],
        });
        // The modes a window shows are the designer's view, like light or
        // dark on their own Mac, so agents work in the design's own.
        let modes = Modes::new();
        if let Some(id) = front.screen.as_deref()
            && let Some(loaded) = self.shown().screen(id)
        {
            let mut screen = json!({ "id": id, "name": loaded.doc.name, "file": loaded.path });
            self.add_area(id, &mut screen);
            reply["screen"] = screen;
            let bp = front.breakpoint.as_deref();
            // One with no look yet is shown as the normal design.
            let state = designed(self.shown(), id, front.state.as_deref());
            let resolved = self.resolve(id, bp, state, &modes, None).ok().map(|r| r.0);
            let at = screen_in_state(self.shown(), id, bp, state)
                .ok()
                .map(|r| r.0);
            let mut selected = Vec::new();
            let mut missing = Vec::new();
            for node_id in &front.selection {
                let shown = resolved.as_ref().and_then(|r| {
                    r.walk()
                        .into_iter()
                        .map(|(n, _)| n)
                        .find(|n| n.id == *node_id)
                });
                let Some(shown) = shown else {
                    missing.push(node_id.clone());
                    continue;
                };
                let mut item = json!({
                    "id": node_id,
                    "name": shown.name,
                    "type": shown.kind,
                    "rect": shown.rect,
                });
                if let Some(c) = &shown.component {
                    item["component"] = json!(c);
                }
                // A slot is in the component's file, so it has no `node`. Its
                // instance is what to give as the `parent` of new layers.
                if let Some(slot) = &shown.slot {
                    item["slot"] = json!(slot);
                    item["parent"] = json!(edit::editable_id(node_id));
                }
                if let Some((node, parent)) = at
                    .as_ref()
                    .and_then(|a| find_node(&a.screen.children, node_id, None))
                {
                    item["parent"] = json!(parent);
                    item["node"] = json!(node);
                }
                selected.push(item);
            }
            reply["selection"] = json!(selected);
            if !missing.is_empty() {
                reply["missing"] = json!(missing);
            }
        } else if let Some(id) = &front.screen {
            reply["missing"] = json!([id]);
        }
        if windows.len() > 1 {
            reply["otherWindows"] = json!(
                windows[1..]
                    .iter()
                    .map(|w| json!({ "screen": w.screen, "breakpoint": w.breakpoint, "state": w.state, "selection": w.selection }))
                    .collect::<Vec<_>>()
            );
        }
        reply
    }

    /// Every layout of a screen side by side, base design first, then its
    /// breakpoints narrowest first, top-aligned with a gap between them.
    pub fn board(&self, screen: &str) -> Result<Vec<BoardFrame>, String> {
        let doc = &self
            .shown()
            .screen(screen)
            .ok_or_else(|| format!("screen `{screen}` does not exist"))?
            .doc;
        let (system, _) = system_breakpoints(self.shown());
        let mut names: Vec<(Option<&str>, Option<f64>)> = vec![(None, None)];
        names.extend(
            system
                .iter()
                .filter(|b| doc.breakpoints.contains_key(&b.name))
                .map(|b| (Some(b.name.as_str()), Some(b.min_width))),
        );
        let mut x = 0.0;
        let mut out = Vec::new();
        for (name, min_width) in names {
            let (at, _) = screen_at(self.shown(), screen, name).map_err(|e| e.to_string())?;
            let (width, height) = (at.screen.width, at.screen.height);
            out.push(BoardFrame {
                breakpoint: name.map(str::to_owned),
                min_width,
                x,
                y: 0.0,
                width,
                height,
            });
            x += width + BOARD_GAP;
        }
        Ok(out)
    }

    /// The screens to draw on a canvas, laid out only where something changed
    /// since the last time. `wide` is for a canvas with more colors than sRGB.
    pub fn frames(
        &mut self,
        shown: Shown,
        modes: &Modes,
        locale: Option<&str>,
        wide: bool,
    ) -> Result<Vec<Frame>, String> {
        let board = match shown {
            Shown::AllBreakpoints(screen, _) => self.board(screen)?,
            _ => Vec::new(),
        };
        let project = self.preview.as_ref().unwrap_or(&self.project);
        // A state with no look yet is drawn as the normal design.
        let shown = match shown {
            Shown::Screen(id, bp, state) => Shown::Screen(id, bp, designed(project, id, state)),
            Shown::AllBreakpoints(id, state) => {
                Shown::AllBreakpoints(id, designed(project, id, state))
            }
            Shown::AllScreens => Shown::AllScreens,
        };
        let mut drawing = self
            .drawn
            .begin(project, self.version, &self.fonts, modes, locale, wide);
        let frames = match shown {
            Shown::Screen(id, bp, state) => {
                drawing.screen(id, bp, state).map(|s| vec![(s, (0.0, 0.0))])
            }
            Shown::AllBreakpoints(id, state) => board
                .iter()
                .map(|f| {
                    Ok((
                        drawing.screen(id, f.breakpoint.as_deref(), state)?,
                        (f.x, f.y),
                    ))
                })
                .collect(),
            Shown::AllScreens => drawing.all_screens(),
        };
        frames.map_err(|e| e.to_string())
    }

    /// How many times the canvas has laid out a screen, for tests.
    pub fn laid_out(&self) -> usize {
        self.drawn.laid_out()
    }

    fn errors_on(&self, screen: &str) -> Vec<Diagnostic> {
        errors_in(&self.project, screen, &self.fonts)
    }

    /// Runs an edit that writes `screen`, then checks it. If the edit adds
    /// errors (a raw color under strict tokens, failing contrast, a missing
    /// token...), the file is restored and the new errors are returned, so the
    /// design system is enforced on every write from people and agents alike.
    fn guarded(
        &mut self,
        screen: &str,
        force: bool,
        edit: impl FnOnce(&mut Project) -> Result<(), String>,
    ) -> Result<Json, String> {
        self.guarded_files(screen, &[], force, edit)
    }

    /// Like `guarded`, for an edit that also writes `other` files (such as a
    /// new component); they are restored and undone together with the screen.
    fn guarded_files(
        &mut self,
        screen: &str,
        other: &[PathBuf],
        force: bool,
        edit: impl FnOnce(&mut Project) -> Result<(), String>,
    ) -> Result<Json, String> {
        let path = self
            .project
            .screens
            .get(screen)
            .map(|l| self.project.root.join(&l.path))
            .unwrap_or_else(|| {
                self.project
                    .root
                    .join("screens")
                    .join(format!("{screen}.json"))
            });
        let paths = std::iter::once(path).chain(other.iter().cloned()).collect();
        self.guarded_paths(Reach::Screen(screen), paths, force, edit)?;
        let check = if self.every_language {
            validate_screen_with
        } else {
            validate_screen_in_source
        };
        let diagnostics = check(&self.project, screen, &self.fonts);
        let mut reply = json!({ "diagnostics": diagnostics });
        self.add_area(screen, &mut reply);
        Ok(reply)
    }

    /// The errors an edit may not add to.
    fn errors_for(&self, reach: Reach) -> Vec<Diagnostic> {
        let mut found = match reach {
            Reach::Screen(screen) => return self.errors_on(screen),
            Reach::Sections => validate_sections(&self.project),
            Reach::Project => validate_project_in_source(&self.project, &self.fonts),
        };
        found.retain(|d| d.severity == Severity::Error);
        found
    }

    /// Runs an edit to the sections, which can write any of their files, `new`
    /// and `screens.json`, as one undo step.
    fn guarded_sections(
        &mut self,
        new: Option<PathBuf>,
        edit: impl FnOnce(&mut Project) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut paths = self.section_files();
        paths.extend(new);
        paths.push(self.project.root.join(screens_core::project::MANIFEST_FILE));
        self.guarded_paths(Reach::Sections, paths, false, edit)?;
        Ok(())
    }

    fn section_files(&self) -> Vec<PathBuf> {
        let sections = self.project.sections.values();
        sections.map(|s| self.project.root.join(&s.path)).collect()
    }

    /// One section as it is shown, with what is wrong in its file.
    fn section_reply(&self, id: &str) -> Json {
        let section = self.project.section(id);
        let mut diagnostics = validate_sections(&self.project);
        diagnostics.retain(|d| d.file.as_ref() == section.as_ref().map(|s| &s.file));
        json!({ "section": section, "diagnostics": diagnostics })
    }

    /// Runs an edit that writes some of `paths`, as one undo step, unless it
    /// adds errors to what it can `reach`. With `force` it can: those are
    /// returned.
    fn guarded_paths(
        &mut self,
        reach: Reach,
        paths: Vec<PathBuf>,
        force: bool,
        edit: impl FnOnce(&mut Project) -> Result<(), String>,
    ) -> Result<Vec<Diagnostic>, String> {
        self.check_not_waiting_for(&paths)?;
        // Reading the project again could wait for the same files.
        let unedited = self.waiting.then(|| self.project.clone());
        let before = self.errors_for(reach);
        let snapshots: Vec<Option<Vec<u8>>> = paths.iter().map(|p| std::fs::read(p).ok()).collect();
        if let Err(e) = edit(&mut self.project) {
            // A failed edit may have written some files; put them back.
            for (p, s) in paths.iter().zip(&snapshots) {
                restore(p, s).map_err(|e| e.to_string())?;
            }
            self.put_back(unedited, &paths)?;
            return Err(e);
        }
        let after = self.errors_for(reach);
        let added: Vec<Diagnostic> = after.into_iter().filter(|d| !before.contains(d)).collect();
        if !added.is_empty() && !force {
            for (p, s) in paths.iter().zip(&snapshots) {
                restore(p, s).map_err(|e| e.to_string())?;
            }
            self.put_back(unedited, &paths)?;
            let mut list: Vec<String> = added.iter().map(|d| d.to_string()).collect();
            if list.len() > MAX_LISTED {
                list.truncate(MAX_LISTED);
                list.push(format!("and {} more", added.len() - MAX_LISTED));
            }
            let message = format!(
                "edit rejected: it would add {} error(s). Fix them, or pass force: true to keep them.\n{}",
                added.len(),
                list.join("\n")
            );
            self.rejected = added;
            return Err(message);
        }
        let files: Vec<FileChange> = paths
            .iter()
            .zip(snapshots)
            .filter_map(|(path, before)| {
                let after = std::fs::read(path).ok();
                (after != before).then_some(FileChange {
                    path: path.clone(),
                    before,
                    after,
                })
            })
            .collect();
        self.record(files, false);
        self.synced(&paths);
        Ok(added)
    }

    /// Says in a reply about a screen whether it is the version to use, or
    /// which one is. `explores` is null in an exploration of something new,
    /// which has no final version yet.
    fn add_area(&self, screen: &str, reply: &mut Json) {
        let project = self.shown();
        let Some(loaded) = project.screen(screen) else {
            return;
        };
        let area = loaded.area();
        reply["area"] = json!(area);
        if area == Area::Exploration {
            reply["explores"] = json!(loaded.doc.explores);
            return;
        }
        let explorations = project.explorations_of(screen);
        if !explorations.is_empty() {
            reply["explorations"] = json!(explorations);
        }
    }

    /// Adds a step to the undo history. A new step ends what could be redone.
    fn record(&mut self, files: Vec<FileChange>, outside: bool) {
        if files.is_empty() {
            return;
        }
        self.redo.clear();
        self.undo.push(Change {
            id: self.next_step,
            files,
            outside,
        });
        self.next_step += 1;
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
    }

    /// Notes that the files on disk are what this session expects, after it
    /// wrote some of `paths` itself.
    fn synced(&mut self, paths: &[PathBuf]) {
        let root = &self.project.root;
        if !self.waiting {
            let now = project_files(root, library_folder(root).as_deref());
            self.known = snapshot(root, &now, &self.known, &self.seen);
            self.seen = now;
            self.fonts.refresh_fonts(&self.project.root);
            return;
        }
        // The others are still being read, and have changed since.
        self.seen.retain(|(p, ..)| !paths.contains(p));
        self.known.retain(|(p, _)| !paths.contains(p));
        for path in paths {
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            self.seen.push(stamp(path.clone(), Some(&meta)));
            if is_design_file(root, path)
                && let Ok(bytes) = std::fs::read(path)
            {
                self.known.push((path.clone(), bytes));
            }
        }
        self.seen.sort();
        self.known.sort();
    }

    /// The project as it was before an edit that was taken back.
    fn put_back(&mut self, unedited: Option<Project>, paths: &[PathBuf]) -> Result<(), String> {
        let Some(project) = unedited else {
            return self.reload();
        };
        self.project = project;
        self.synced(paths);
        Ok(())
    }

    /// Refuses to write files whose newer contents are still being read, as
    /// that would overwrite someone else's work.
    fn check_not_waiting_for(&self, paths: &[PathBuf]) -> Result<(), String> {
        if !self.waiting {
            return Ok(());
        }
        let root = &self.project.root;
        let now = project_files(root, library_folder(root).as_deref());
        let find = |files: &[Stamp], path: &PathBuf| files.iter().find(|f| f.0 == *path).cloned();
        match paths.iter().any(|p| find(&now, p) != find(&self.seen, p)) {
            true => Err(STILL_READING.into()),
            false => Ok(()),
        }
    }

    /// Takes over what a [`Reading`] found, and replies like
    /// `reload_if_changed`. When files changed since it began, `pending` is
    /// true and the app reads again.
    pub fn take(&mut self, reading: Reading) -> Json {
        self.version += 1;
        if let Some(fonts) = reading.fonts {
            self.fonts = fonts;
            self.unreported.get_or_insert(Json::Null);
            self.reviewed = None;
        }
        let root = &self.project.root;
        let now = project_files(root, library_folder(root).as_deref());
        self.waiting = now != self.seen;
        if self.waiting && now == reading.seen {
            self.waiting = false;
            match reading.project {
                Ok(project) => self.land(now, project, reading.files),
                // Tried again next time, like in `absorb_outside_changes`.
                Err(error) => {
                    self.held = false;
                    return json!({ "ok": false, "error": error });
                }
            }
        }
        if !self.waiting {
            self.let_go();
        }
        let mut reply = self.outside_change();
        reply["ok"] = json!(true);
        reply["pending"] = json!(self.waiting);
        reply
    }

    /// Ends `hold_files`, once what git did has been read.
    fn let_go(&mut self) {
        self.held = false;
        // Still here when no design file is different, but the commit may be.
        if let Some(Landed::Commit) = self.landed.take() {
            self.outside = None;
            self.two_commits = None;
        }
    }

    /// Lists the files, and says in `pending` whether any has to be read.
    fn look(&mut self) -> Json {
        // Where the library was when the project was read, as `screens.json` may
        // have to be downloaded. When it names another, it has changed itself.
        let library = self.project.library.as_ref().map(|l| &*l.folder);
        let fonts = self.fonts.fonts_changed(&self.project.root, library);
        self.waiting = fonts || project_files(&self.project.root, library) != self.seen;
        let mut reply = self.outside_change();
        reply["pending"] = json!(self.waiting);
        reply["fonts"] = json!(fonts);
        reply
    }

    /// What `reload_if_changed` says about changes picked up since last time.
    fn outside_change(&mut self) -> Json {
        let outside = self.unreported.take();
        json!({ "changed": outside.is_some(), "outside": outside.unwrap_or(Json::Null) })
    }

    /// Picks up files changed outside the app (an agent over MCP, the CLI,
    /// git) since this session last looked, and records the change as one
    /// undo step, so it can be undone like any other edit and the history
    /// before it still applies. The step joins the group of outside changes a
    /// person has not seen yet; see [`Outside`].
    fn absorb_outside_changes(&mut self) -> Result<(), String> {
        self.waiting = false;
        let root = &self.project.root;
        let now = project_files(root, library_folder(root).as_deref());
        // Fonts change how the design looks, like the tokens do, but they are
        // not design files, so there is no undo step for them.
        let new_fonts = self.fonts.refresh_fonts(&self.project.root);
        if new_fonts {
            self.unreported.get_or_insert(Json::Null);
            self.reviewed = None;
        }
        if now == self.seen {
            return Ok(());
        }
        // A project that can't be opened, such as one an agent is in the
        // middle of writing, is tried again next time, with nothing recorded.
        let project = Project::open(&self.project.root).map_err(|e| e.to_string())?;
        let disk = snapshot(&self.project.root, &now, &self.known, &self.seen);
        self.land(now, project, disk);
        Ok(())
    }

    /// Records what is on the disk now, `project` with its files in `disk`, as
    /// an outside change.
    fn absorb(&mut self, now: Vec<Stamp>, project: Project, disk: Vec<(PathBuf, Vec<u8>)>) {
        let mut files = Vec::new();
        for (path, before) in &self.known {
            let after = disk.iter().find(|(p, _)| p == path).map(|(_, b)| b);
            if after != Some(before) {
                files.push(FileChange {
                    path: path.clone(),
                    before: Some(before.clone()),
                    after: after.cloned(),
                });
            }
        }
        for (path, after) in &disk {
            if !self.known.iter().any(|(p, _)| p == path) {
                files.push(FileChange {
                    path: path.clone(),
                    before: None,
                    after: Some(after.clone()),
                });
            }
        }
        let before = std::mem::replace(&mut self.project, project);
        // What was read above. A file written since is another change.
        self.seen = now;
        self.known = disk;
        self.preview = None;
        let last = self.undo.last().map(|c| c.id);
        let follows = |group: &Outside| !group.closed && group.steps.last().copied() == last;
        if files.is_empty() {
            self.unreported.get_or_insert(Json::Null);
            if let Some(group) = self.outside.as_mut().filter(|g| follows(g)) {
                group.restart();
            }
            return;
        }
        let step = self.next_step;
        if self.tracking {
            let root = &self.project.root;
            let written = || {
                let files = files.iter();
                files.map(|f| (relative(&f.path, root), &f.before, &f.after))
            };
            match &mut self.outside {
                Some(group) if follows(group) => group.add(step, written()),
                group => *group = Some(Outside::new(before, step, written())),
            }
            // An agent that put everything back changed nothing.
            if self.outside.as_ref().is_some_and(Outside::is_empty) {
                self.outside = None;
            }
        }
        self.record(files, true);
        let step = self.undo.last().expect("just recorded");
        self.unreported = Some(step.describe(&self.project.root));
    }

    /// Whether the last steps in the undo history are the group of outside
    /// changes, all of it. Not after an edit made in the app, or with more
    /// changes than the history holds.
    fn outside_is_last(&self) -> bool {
        self.outside.as_ref().is_some_and(|group| {
            let start = self.undo.len().checked_sub(group.steps.len());
            start.is_some_and(|start| {
                let last = self.undo[start..].iter().map(|c| c.id);
                last.eq(group.steps.iter().copied())
            })
        })
    }

    /// Compares the project before the group of outside changes with how it
    /// was left, a screen at a time until `budget` runs out.
    fn outside_reply(&mut self, budget: Option<Duration>) -> Json {
        let undoable = self.outside_is_last();
        let Some(group) = &mut self.outside else {
            return json!({ "group": null, "done": true, "screens": [] });
        };
        group.compare(&self.project, &self.fonts, budget);
        json!({
            "group": {
                "id": group.id,
                "steps": group.steps.len(),
                "files": group.files(),
                "undoable": undoable,
            },
            "done": group.done(),
            "screens": group.screens(),
        })
    }

    /// The group an app means by `group`, which can be gone by now.
    fn outside_group(&mut self, req: &Json) -> Result<&mut Outside, String> {
        let id = req.get("group").and_then(Json::as_u64);
        self.outside
            .as_mut()
            .filter(|g| Some(g.id) == id)
            .ok_or_else(|| "there are newer changes, or these were undone".into())
    }

    /// Undoes every step of the group of outside changes, all or nothing.
    /// Each goes on the redo history as if undone by itself.
    fn undo_outside(&mut self, req: &Json) -> Result<Json, String> {
        let seen = req.get("steps").and_then(Json::as_u64);
        let steps = self.outside_group(req)?.steps.len();
        // Never undo what the person has not been told about.
        if seen != Some(steps as u64) {
            return Err("more changes just came in".into());
        }
        if !self.outside_is_last() {
            let last = self.undo.last().map(|c| c.id);
            let group = self.outside.as_ref().and_then(|g| g.steps.last().copied());
            return Err(if last == group {
                format!("only the last {MAX_UNDO} changes can be undone, one at a time")
            } else {
                "you have edited the project since, so undo your own edits first".into()
            });
        }
        let start = self.undo.len() - steps;
        // Every file as it is now, and as it was before the first step.
        let mut files: Vec<FileChange> = Vec::new();
        for f in self.undo[start..].iter().flat_map(|c| &c.files) {
            match files.iter_mut().find(|k| k.path == f.path) {
                Some(known) => known.after = f.after.clone(),
                None => files.push(FileChange {
                    path: f.path.clone(),
                    before: f.before.clone(),
                    after: f.after.clone(),
                }),
            }
        }
        files.retain(|f| f.before != f.after);
        if files.iter().any(|f| std::fs::read(&f.path).ok() != f.after) {
            return Err("the files have changed since".into());
        }
        for (i, f) in files.iter().enumerate() {
            if let Err(e) = restore(&f.path, &f.before) {
                for f in &files[..=i] {
                    let _ = restore(&f.path, &f.after);
                }
                return Err(e.to_string());
            }
        }
        let undone = self.undo.split_off(start);
        self.redo.extend(undone.into_iter().rev());
        self.outside = None;
        self.unreported = None;
        self.reload()?;
        let files: Vec<String> = files
            .iter()
            .map(|f| relative(&f.path, &self.project.root))
            .collect();
        Ok(json!({ "files": files, "steps": steps }))
    }

    /// Undoes or redoes this session's last edit. If an agent, the CLI or git
    /// has changed the file since, the edit is left alone rather than
    /// overwriting their work.
    fn step_history(&mut self, back: bool) -> Result<Json, String> {
        let stack = if back { &mut self.undo } else { &mut self.redo };
        let Some(change) = stack.pop() else {
            return Err(format!("nothing to {}", if back { "undo" } else { "redo" }));
        };
        fn pick(f: &FileChange, back: bool) -> (&Option<Vec<u8>>, &Option<Vec<u8>>) {
            if back {
                (&f.after, &f.before)
            } else {
                (&f.before, &f.after)
            }
        }
        if change
            .files
            .iter()
            .any(|f| std::fs::read(&f.path).ok() != *pick(f, back).0)
        {
            // Older steps on these files no longer apply either.
            let touched: Vec<PathBuf> = change.files.iter().map(|f| f.path.clone()).collect();
            let keep = |c: &Change| !c.files.iter().any(|f| touched.contains(&f.path));
            self.undo.retain(keep);
            self.redo.retain(keep);
            return Err("this screen was changed outside the app, so earlier edits can no longer be undone or redone".into());
        }
        for f in &change.files {
            restore(&f.path, pick(f, back).1).map_err(|e| e.to_string())?;
        }
        let reply = change.describe(&self.project.root);
        if change.outside {
            // The person has dealt with it.
            self.unreported = None;
            self.outside = None;
        }
        if back {
            self.redo.push(change);
        } else {
            self.undo.push(change);
        }
        self.reload()?;
        Ok(reply)
    }

    /// Reads the project again after a branch switch or a pull. Neither is an
    /// edit, so it is no undo step: undoing it would write one commit's files
    /// into another. Earlier steps stay, except those on files that are
    /// different now.
    fn moved_to_commit(&mut self) -> Result<(), String> {
        let before = std::mem::take(&mut self.known);
        self.reload()?;
        self.keep_steps(&before);
        Ok(())
    }

    /// Drops the undo steps on files that a move to another commit changed
    /// from how they were in `before`.
    fn keep_steps(&mut self, before: &[(PathBuf, Vec<u8>)]) {
        self.outside = None;
        self.two_commits = None;
        let known = &self.known;
        let keep = |c: &Change| {
            let on = |files: &[(PathBuf, Vec<u8>)], path: &PathBuf| {
                files
                    .iter()
                    .find(|(p, _)| p == path)
                    .map(|(_, b)| b.clone())
            };
            c.files
                .iter()
                .all(|f| on(before, &f.path) == on(known, &f.path))
        };
        self.undo.retain(keep);
        self.redo.retain(keep);
    }

    /// Takes over what is on the disk now, `project` with its files in `disk`:
    /// what git did there on another thread, or else an outside change.
    fn land(&mut self, now: Vec<Stamp>, project: Project, disk: Vec<(PathBuf, Vec<u8>)>) {
        match self.landed.take() {
            None => self.absorb(now, project, disk),
            Some(Landed::Edit) => {
                self.absorb(now, project, disk);
                self.outside = None;
            }
            Some(Landed::Commit) => {
                let before = std::mem::replace(&mut self.known, disk);
                self.project = project;
                self.seen = now;
                self.preview = None;
                self.unreported.get_or_insert(Json::Null);
                self.keep_steps(&before);
            }
        }
    }

    fn repo(&self) -> Result<Repo, String> {
        Repo::open(&self.project.root).map_err(|e| e.to_string())
    }

    fn backups(&self) -> Option<PathBuf> {
        self.state_dir.as_deref().map(backups_beside)
    }

    fn history(&self) -> Result<History, GitError> {
        local::history(&self.project.root, self.backups().as_deref())
    }

    /// Makes sure `committed` is the last commit.
    fn load_committed(&mut self, repo: &Repo) -> Result<(), String> {
        let head = repo.head().map_err(|e| e.to_string())?;
        if self.committed.as_ref().is_none_or(|c| c.commit != head) {
            self.committed = Some(Committed::load(repo).map_err(|e| e.to_string())?);
        }
        Ok(())
    }

    /// The short hash of the commit a review compares with, or `None` before
    /// the first one.
    fn committed_hash(&self) -> Option<&str> {
        let commit = self.committed.as_ref()?.commit.as_deref()?;
        Some(commit.get(..7).unwrap_or(commit))
    }

    /// Changes whenever what `git_screens` says could: with the last commit,
    /// the project as loaded, and the changed files git lists, which include
    /// images.
    fn review_state(&self) -> Result<u64, String> {
        use std::hash::{Hash, Hasher};
        let repo = self.repo()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        repo.head().map_err(|e| e.to_string())?.hash(&mut h);
        self.seen.hash(&mut h);
        for c in repo.status().map_err(|e| e.to_string())?.changes {
            let meta = std::fs::metadata(self.project.root.join(&c.path)).ok();
            let at = meta.map(|m| (m.len(), m.modified().ok()));
            (c.path, c.old_path, at).hash(&mut h);
        }
        Ok(h.finish())
    }

    /// Runs `f` on the project compared with the last commit, both shown in
    /// `modes`.
    fn review<T>(
        &mut self,
        modes: &Modes,
        f: impl FnOnce(&Review, &SkiaRasterRenderer) -> Result<T, String>,
    ) -> Result<T, String> {
        let repo = self.repo()?;
        self.load_committed(&repo)?;
        let committed = self.committed.as_ref().expect("just loaded");
        let status = repo.status().map_err(|e| e.to_string())?;
        let review = Review::new(&repo, committed, &self.project, &status, &self.fonts)
            .map_err(|e| e.to_string())?
            .in_modes(modes);
        f(&review, &self.fonts)
    }

    /// Two full commit hashes from a request, `before` and `after`.
    fn commit_pair(commits: &Json) -> Result<(String, String), String> {
        let hash = |key: &str| {
            let hash = commits[key].as_str().unwrap_or_default();
            let valid = hash.len() >= 40 && hash.bytes().all(|b| b.is_ascii_hexdigit());
            let hash = valid.then(|| hash.to_owned());
            hash.ok_or_else(|| format!("`commits` needs the full commit hash `{key}`"))
        };
        Ok((hash("before")?, hash("after")?))
    }

    /// Runs `f` on two commits compared, instead of the project with the last
    /// one as [`Session::review`] does.
    fn review_commits<T>(
        &mut self,
        commits: &Json,
        modes: &Modes,
        f: impl FnOnce(&Review, &SkiaRasterRenderer) -> Result<T, String>,
    ) -> Result<T, String> {
        let (before, after) = Self::commit_pair(commits)?;
        let loaded = self.two_commits.as_ref().is_some_and(|c| {
            (c.before.commit.as_ref(), c.after.commit.as_ref()) == (Some(&before), Some(&after))
        });
        let repo = self.repo()?;
        let err = |e: GitError| e.to_string();
        if !loaded {
            let (changes, others) = repo.changes_and_others(&before, &after).map_err(err)?;
            self.two_commits = Some(TwoCommits {
                changes,
                others,
                before: Committed::at(&repo, Some(before)).map_err(err)?,
                after: Committed::at(&repo, Some(after)).map_err(err)?,
            });
        }
        let two = self.two_commits.as_ref().expect("just loaded");
        let (before, after) = (&two.before, &two.after);
        let review = Review::commits(
            &repo,
            before,
            after,
            &self.project,
            &two.changes,
            &self.fonts,
        )
        .map_err(err)?;
        let error = || after.error().unwrap_or("there is no project there");
        let review = review.ok_or_else(|| format!("that version can't be read: {}", error()))?;
        f(&review.in_modes(modes), &self.fonts)
    }

    fn reload(&mut self) -> Result<(), String> {
        self.project = Project::open(&self.project.root).map_err(|e| e.to_string())?;
        self.waiting = false;
        self.synced(&[]);
        Ok(())
    }

    pub fn handle(&mut self, request: &Json) -> Json {
        self.rejected.clear();
        self.version += 1;
        // Reads keep showing the preview; anything else ends it first, so
        // writes and undo always start from what is on disk.
        let cmd = request.get("cmd").and_then(Json::as_str).unwrap_or("");
        if self.waiting && ["undo", "redo", "undo_outside"].contains(&cmd) {
            return json!({ "ok": false, "error": STILL_READING });
        }
        if self.held && !PREVIEW_KEEPS.contains(&cmd) {
            return json!({ "ok": false, "error": HELD });
        }
        if !PREVIEW_KEEPS.contains(&cmd) {
            self.preview = None;
            // A write or undo starts from what is on disk, so an outside
            // change made since the last poll is its own undo step first.
            // While one is being read, an edit comes before it. Git changes any
            // file, so its commands read everything themselves.
            let absorbed = match self.waiting && !cmd.starts_with("git_") {
                true => Ok(()),
                false => self.absorb_outside_changes(),
            };
            if let Err(error) = absorbed {
                return json!({ "ok": false, "error": error });
            }
            // The outside changes are compared with how they left the
            // project, not with what the person does next.
            if let Some(group) = &mut self.outside {
                group.freeze(&self.project);
            }
        }
        match self.dispatch(request) {
            Ok(mut reply) => {
                if let Some(obj) = reply.as_object_mut() {
                    obj.insert("ok".into(), Json::Bool(true));
                }
                reply
            }
            Err(error) if self.rejected.is_empty() => json!({ "ok": false, "error": error }),
            Err(error) => json!({ "ok": false, "error": error, "rejected": self.rejected }),
        }
    }

    fn dispatch(&mut self, req: &Json) -> Result<Json, String> {
        let s = |key: &str| {
            req.get(key)
                .and_then(Json::as_str)
                .ok_or_else(|| format!("missing string `{key}`"))
        };
        let n = |key: &str| {
            req.get(key)
                .and_then(Json::as_f64)
                .ok_or_else(|| format!("missing number `{key}`"))
        };
        let cmd = s("cmd")?;
        // Optional on every screen command: work on this breakpoint of the screen.
        let bp = req.get("breakpoint").and_then(Json::as_str);
        // And on those in `TAKES_STATE`: one of the screen's states. Reads show
        // it on top of the breakpoint, and edits change it at every width.
        let state = match req.get("state") {
            None | Some(Json::Null) => None,
            Some(Json::String(name)) => Some(name.as_str()).filter(|n| *n != DEFAULT_STATE),
            Some(_) => return Err("`state` must be a state's name, such as `empty`".into()),
        };
        if state.is_some() && !TAKES_STATE.contains(&cmd) {
            return Err(format!("`{cmd}` is not about one state; leave out `state`"));
        }
        // The design an edit changes.
        // The app edits what it shows: a state, also at a breakpoint, and one
        // with no look yet, which looks like the normal design until then.
        let as_shown = req["asShown"] == json!(true);
        let at = match (state, bp) {
            (Some(name), Some(_)) if as_shown => Ok(At::state(name)),
            (Some(_), Some(_)) => Err(String::from(
                "an edit is to a state, which has it at every width, or from a breakpoint up; leave out `breakpoint` or `state`",
            )),
            (Some(name), None) => Ok(At::state(name)),
            (None, bp) => Ok(At::from(bp)),
        };
        let named = state;
        let state = match (as_shown, req["screen"].as_str()) {
            (true, Some(screen)) => designed(self.shown(), screen, state),
            _ => state,
        };
        let place = Place {
            breakpoint: bp,
            state,
        };
        // Optional on commands that show a screen: preview these token modes.
        let modes = self.preview_modes(req.get("modes"));
        // And to show it in another language.
        let locale = self.preview_locale(req.get("locale"));
        let num = |key: &str| req.get(key).and_then(Json::as_f64);
        // Writes that add validation errors are rolled back unless `force` is set.
        let force = req.get("force").and_then(Json::as_bool).unwrap_or(false);
        match cmd {
            // The app shares what this window shows, for agents to read with
            // `app_state`. Send it whenever the screen, breakpoint, state
            // or selection changes, with `active` when the window becomes key.
            "publish_state" => {
                let Some(dir) = self.state_dir.clone() else {
                    return Ok(json!({ "published": false }));
                };
                let text = |key: &str| req.get(key).and_then(Json::as_str).map(str::to_owned);
                let selection: Vec<String> = req
                    .get("selection")
                    .and_then(Json::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let now = app_state::now_ms();
                let active = req.get("active").and_then(Json::as_bool).unwrap_or(false);
                let previous = self.window.take();
                let window = WindowState {
                    version: app_state::STATE_VERSION,
                    project: self.project.root.clone(),
                    pid: std::process::id(),
                    window: previous
                        .as_ref()
                        .map(|w| w.window.clone())
                        .unwrap_or_else(app_state::new_window_id),
                    active_at: match (&previous, active) {
                        (Some(w), false) => w.active_at,
                        _ => now,
                    },
                    updated_at: now,
                    screen: text("screen"),
                    breakpoint: text("breakpoint"),
                    state: named.map(str::to_owned),
                    show_all: req.get("showAll").and_then(Json::as_bool).unwrap_or(false),
                    selection,
                };
                let result = app_state::write(&dir, &window);
                self.window = Some(window);
                result.map_err(|e| format!("could not share app state: {e}"))?;
                Ok(json!({ "published": true }))
            }
            "app_state" => Ok(self.app_state_reply()),
            "project" => {
                let p = &self.project;
                let (system, _) = system_breakpoints(p);
                let list = |screens: Vec<&Loaded<Screen>>| -> Vec<Json> {
                    screens.into_iter().map(|s| {
                        // The screen's breakpoints in the system's order, with frame sizes.
                        let bps: Vec<Json> = system
                            .iter()
                            .filter_map(|b| s.doc.breakpoints.get(&b.name).map(|e| (b, e)))
                            .map(|(b, e)| json!({ "name": b.name, "width": e.width.unwrap_or(b.min_width), "height": e.height.unwrap_or(s.doc.height) }))
                            .collect();
                        let mut row = json!({ "id": s.doc.id, "name": s.doc.name, "file": s.path, "width": s.doc.width, "height": s.doc.height, "breakpoints": bps });
                        if !s.doc.states.is_empty() {
                            let mut states = states::progress(&s.doc);
                            states.retain(|name, _| s.doc.states.contains_key(*name));
                            row["states"] = json!(states);
                        }
                        self.add_area(&s.doc.id, &mut row);
                        if let Some(section) = p.section_of(&s.doc.id) {
                            row["section"] = json!(section.doc.id);
                        }
                        row
                    })
                    .collect()
                };
                let screens = list(p.ordered_screens());
                let explorations = list(p.explorations());
                let components: Vec<Json> = p
                    .components
                    .values()
                    .map(|c| {
                        let mut row = json!({ "id": c.doc.id, "name": c.doc.name, "file": c.path, "props": c.doc.props, "slots": c.doc.slots, "code": c.doc.code });
                        if !c.doc.states.is_empty() {
                            row["states"] = json!(component_states::in_order(&c.doc));
                        }
                        if p.in_library(&c.path) {
                            row["library"] = json!(true);
                        }
                        row
                    })
                    .collect();
                // The project's canvas colors, as the sRGB hex the canvas
                // draws and as authored. Dark falls back to light.
                let color = |css: Option<&str>| {
                    css.and_then(|css| {
                        screens_core::Color::parse(css)
                            .map(|c| json!({ "hex": c.to_hex(), "css": css }))
                    })
                };
                let bg = &p.manifest.canvas;
                let canvas = json!({
                    "light": color(bg.background_for(false)),
                    "dark": color(bg.background_for(true)),
                    "darkIsOwn": bg.background_dark.is_some(),
                });
                Ok(
                    json!({ "name": p.manifest.name, "root": p.root, "breakpoints": system, "collections": p.modes.collections, "resolver": p.modes.file, "designSystem": design_system::design_system(p), "locales": p.strings.locales(), "sourceLocale": p.strings.source_locale, "screens": screens, "explorations": explorations, "sections": p.ordered_sections(), "components": components, "canvas": canvas, "strictTokens": p.manifest.rules.strict_tokens }),
                )
                .map(|mut reply: Json| {
                    // For agents, who commit with their own git.
                    if req["repository"] == json!(true) {
                        reply["repository"] = self.history().map_or(Json::Null, |h| {
                            let mut found = json!({ "root": h.root, "local": h.local });
                            if let Some(s) = h.synced {
                                found["synced"] = json!(s.service);
                            }
                            if let Some(s) = h.surrounding {
                                found["surrounding"] = json!({ "root": s.root });
                            }
                            found
                        });
                    }
                    reply
                })
            }
            // Everything the canvas needs to show one screen.
            "screen" => self.screen_reply(s("screen")?, bp, state, &modes?, locale?.as_deref()),
            // Shows a `set` without writing it, and replies like `screen`.
            // Each preview replaces the last one; `set` writes the final
            // value as one undo step, and `end_preview` drops it. `rejected`
            // lists the errors the change would add, which make `set` refuse
            // it, so apps can say so before the person commits.
            "preview" => {
                let at = at?;
                let (modes, locale) = (modes?, locale?);
                let (screen, node) = (s("screen")?, s("node")?);
                let mut draft = self.project.detached();
                if req.get("edits").is_some() {
                    // A path's points instead of a field, as `edit_path` has.
                    // They are counted from the saved path, not the last preview.
                    self.preview = None;
                    let resolved = self.resolve_for_edit(screen, at, bp, locale.as_deref())?;
                    edit::edit_path_at(&mut draft, screen, &resolved, node, &path_edits(req)?, at)
                        .map_err(|e| e.to_string())?;
                } else if req.get("strings").is_some() {
                    // The words of strings instead of a field, as `set_strings`
                    // has. `locale` is the language shown.
                    let written = req["stringsLocale"].as_str();
                    let texts = by_id(req, "strings")?;
                    edit::set_strings(&mut draft, written, &texts, &BTreeMap::new())
                        .map_err(|e| e.to_string())?;
                } else {
                    let value = req.get("value").cloned().unwrap_or(Json::Null);
                    edit::set_field_at(&mut draft, screen, node, s("field")?, value, at)
                        .map_err(|e| e.to_string())?;
                }
                let before = self.errors_on(screen);
                self.preview = Some(draft);
                let state = match as_shown {
                    true => designed(self.shown(), screen, named),
                    false => named,
                };
                let mut reply = self.screen_reply(screen, bp, state, &modes, locale.as_deref())?;
                let rejected: Vec<Diagnostic> = if force {
                    Vec::new()
                } else {
                    errors_in(self.shown(), screen, &self.fonts)
                        .into_iter()
                        .filter(|d| !before.contains(d))
                        .collect()
                };
                reply["rejected"] = json!(rejected);
                Ok(reply)
            }
            "end_preview" => Ok(json!({})),
            // The font families in the project's `assets/`, and their files,
            // then the names of the others installed here.
            "fonts" => Ok(json!({
                "fonts": self.fonts.project_fonts().collect::<Vec<_>>(),
                "installed": self.fonts.installed_families(),
            })),
            // The weights and styles `family` comes in, null if it is missing.
            "font_styles" => Ok(json!({ "styles": self.fonts.font_styles(s("family")?) })),
            "validate" => {
                Ok(json!({ "diagnostics": validate_project_with(self.shown(), &self.fonts) }))
            }
            "a11y" => {
                let (resolved, _) =
                    self.resolve(s("screen")?, bp, state, &modes?, locale?.as_deref())?;
                let mut reply = json!({
                    "readingOrder": accessibility_tree(&resolved),
                    "diagnostics": check_screen_in(&self.project, &resolved),
                });
                // What is announced and where focus goes as the state appears.
                if let Some(arrival) = states::arrival(&self.project, &resolved) {
                    reply["arrival"] = json!(arrival);
                }
                Ok(reply)
            }
            "hit" => {
                let (resolved, _) =
                    self.resolve(s("screen")?, bp, state, &modes?, locale?.as_deref())?;
                let slack = req.get("slack").and_then(Json::as_f64);
                let slack = slack.unwrap_or(edit::PATH_SLACK);
                Ok(json!({ "node": edit::hit_test(&resolved, n("x")?, n("y")?, slack) }))
            }
            "move" => {
                let (screen, node, dx, dy) = (s("screen")?, s("node")?, n("dx")?, n("dy")?);
                // As it is drawn in the language shown.
                let at = at?;
                let resolved = self.resolve_for_edit(screen, at, bp, locale?.as_deref())?;
                let mut dx = edit::stored_dx(&resolved, node, dx);
                let mut dy = dy;
                // Shown at a breakpoint that puts the layer somewhere else, the
                // state gets the place it is dragged to there.
                if let (At::State(_), Some(_)) = (at, bp) {
                    let place = |bp| {
                        let state = resolved.state.as_deref();
                        let (at, _) = screen_in_state(&self.project, screen, bp, state).ok()?;
                        let (node, _) = find_node(&at.screen.children, node, None)?;
                        let number = |v: &Option<NumValue>| match v {
                            Some(NumValue::Num(v)) => *v,
                            _ => 0.0,
                        };
                        Some((number(&node.x), number(&node.y)))
                    };
                    if let (Some(here), Some(base)) = (place(bp), place(None)) {
                        dx += if dx == 0.0 { 0.0 } else { here.0 - base.0 };
                        dy += if dy == 0.0 { 0.0 } else { here.1 - base.1 };
                    }
                }
                self.guarded(screen, force, |p| {
                    edit::move_node_at(p, screen, node, dx, dy, at).map_err(|e| e.to_string())
                })
            }
            "set" => {
                let value = req.get("value").cloned().unwrap_or(Json::Null);
                let (screen, node, field) = (s("screen")?, s("node")?, s("field")?);
                let at = at?;
                // Agents see references, so plain text over one is a mistake
                // that leaves its translations behind.
                if req["keepStrings"] == json!(true)
                    && !force
                    && let Some(old) =
                        edit::replaced_string(&self.project, screen, node, field, &value, at)
                {
                    return Err(format!(
                        "`{field}` of `{node}` shows a string, `{old}`. Change its words in the string files, which changes them everywhere it is used, or set `{field}` to another string. To put plain text here, which can't be translated, force it."
                    ));
                }
                self.guarded(screen, force, |p| {
                    edit::set_field_at(p, screen, node, field, value, at).map_err(|e| e.to_string())
                })
            }
            // Sets a token mode on the screen, or on a frame or instance
            // (`node`) and everything in it. `mode: null` goes back to
            // inheriting. Unlike `modes`, this is an edit to the file.
            "set_mode" => {
                let (screen, collection) = (s("screen")?, s("collection")?);
                let node = req.get("node").and_then(Json::as_str);
                let mode = match req.get("mode") {
                    Some(Json::Null) => None,
                    Some(Json::String(m)) => Some(m.as_str()),
                    _ => return Err("`mode` must be a mode's name, or null to inherit".into()),
                };
                self.guarded(screen, force, |p| {
                    edit::set_mode(p, screen, node, collection, mode, at?)
                        .map_err(|e| e.to_string())
                })
            }
            // `parent` can be an instance, with `slot` for which slot.
            "add_node" => {
                let screen = s("screen")?;
                let mut node: Node =
                    serde_json::from_value(req.get("node").cloned().unwrap_or(Json::Null))
                        .map_err(|e| format!("invalid node: {e}"))?;
                if let Some(slot) = slot_in(req)? {
                    node.slot = Some(slot.to_owned());
                }
                let parent = req.get("parent").and_then(Json::as_str);
                let index = req.get("index").and_then(Json::as_u64).map(|i| i as usize);
                self.guarded(screen, force, |p| {
                    edit::insert_node_at(p, screen, parent, index, node, at?)
                        .map_err(|e| e.to_string())
                })
            }
            "remove_node" => {
                let (screen, node) = (s("screen")?, s("node")?);
                self.guarded(screen, force, |p| {
                    edit::remove_node_at(p, screen, node, at?).map_err(|e| e.to_string())
                })
            }
            // At a breakpoint, only the order from there up changes, `index`
            // is in the order shown there, and null goes back to the
            // narrower layout's order.
            "reorder_node" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let index = match req.get("index") {
                    Some(Json::Null) => None,
                    Some(i) => Some(i.as_u64().ok_or("`index` must be a whole number")? as usize),
                    None => return Err("missing `index`".into()),
                };
                self.guarded(screen, force, |p| {
                    edit::reorder_node_at(p, screen, node, index, at?).map_err(|e| e.to_string())
                })
            }
            "add_auto_layout" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let direction = serde_json::from_value(
                    req.get("direction").cloned().unwrap_or(json!("column")),
                )
                .map_err(|_| "`direction` must be `row` or `column`".to_owned())?;
                self.guarded(screen, force, |p| {
                    edit::add_auto_layout_at(p, screen, node, direction, at?)
                        .map_err(|e| e.to_string())
                })
            }
            // The node tree is shared by the base design and every breakpoint.
            "group" => {
                let (screen, id) = (s("screen")?, s("id")?);
                let nodes: Vec<String> =
                    serde_json::from_value(req.get("nodes").cloned().unwrap_or(Json::Null))
                        .map_err(|_| "`nodes` must be a list of node ids".to_owned())?;
                let direction = match req.get("direction") {
                    None | Some(Json::Null) => None,
                    Some(d) => Some(
                        serde_json::from_value(d.clone())
                            .map_err(|_| "`direction` must be `row` or `column`".to_owned())?,
                    ),
                };
                let (resolved, _) = self.resolve(screen, None, None, &Modes::new(), None)?;
                self.guarded(screen, force, |p| {
                    edit::group_nodes(p, screen, &resolved, &nodes, id, direction)
                        .map_err(|e| e.to_string())
                })
            }
            "move_into" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let parent = match req.get("parent") {
                    None | Some(Json::Null) => None,
                    Some(p) => Some(p.as_str().ok_or("`parent` must be a node id or null")?),
                };
                let index = match req.get("index") {
                    None | Some(Json::Null) => None,
                    Some(i) => Some(i.as_u64().ok_or("`index` must be a whole number")? as usize),
                };
                let slot = slot_in(req)?;
                let (resolved, _) = self.resolve(screen, None, None, &Modes::new(), None)?;
                self.guarded(screen, force, |p| {
                    edit::move_into(p, screen, &resolved, node, parent, slot, index, bp)
                        .map_err(|e| e.to_string())
                })
            }
            "ungroup" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let (resolved, _) = self.resolve(screen, None, None, &Modes::new(), None)?;
                let mut children = Vec::new();
                let mut reply = self.guarded(screen, force, |p| {
                    children = edit::ungroup_node(p, screen, &resolved, node)
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })?;
                reply["children"] = json!(children);
                Ok(reply)
            }
            // Turns a layer into a new component and puts an instance in its
            // place: one undo step over both files.
            "create_component" => {
                let (screen, node, id, name) = (s("screen")?, s("node")?, s("id")?, s("name")?);
                let file = self
                    .project
                    .root
                    .join("components")
                    .join(format!("{id}.json"));
                if file.exists() {
                    return Err(format!("components/{id}.json already exists"));
                }
                self.guarded_files(screen, &[file], force, |p| {
                    edit::create_component(p, screen, node, id, name).map_err(|e| e.to_string())
                })
            }
            // Turns a layer's raw color or size into a new design token and
            // points the field at it: one undo step over the screen and the
            // token file.
            "promote_to_token" => {
                let (screen, node, field, token) =
                    (s("screen")?, s("node")?, s("field")?, s("token")?);
                let file = edit::token_file_for(&self.project, token);
                let mut reply =
                    self.guarded_files(screen, std::slice::from_ref(&file), force, |p| {
                        edit::promote_to_token(p, screen, node, field, token, at?)
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    })?;
                let rel = file
                    .strip_prefix(&self.project.root)
                    .unwrap_or(&file)
                    .to_string_lossy()
                    .replace('\\', "/");
                reply["file"] = json!(rel);
                reply["reference"] = json!(format!("{{{token}}}"));
                Ok(reply)
            }
            // Imports a token `file`, the JSON or CSS `files` of one design system, or
            // a DTCG `document`, as one undo step. The last two need a `name`.
            // It replaces the file of an earlier import, but not one with other
            // changes unless it is to `overwrite`. The JSON files in `dark` give the
            // values of the dark mode. With `check` it writes
            // nothing, and only replies with what would change.
            "import_tokens" => {
                let given = |key: &str| req.get(key).filter(|v| !v.is_null());
                // A full path stays as it is.
                let at = |file: &Json| {
                    let file = file.as_str().ok_or("each file must be a path");
                    file.map(|f| self.project.root.join(f))
                };
                let name = given("name").map(|_| s("name")).transpose()?;
                let list = |key: &str| match given(key) {
                    None => Ok(Vec::new()),
                    Some(files) => {
                        let files = files.as_array();
                        let files = files.ok_or(format!("`{key}` must be a list"))?;
                        files.iter().map(|f| at(f).map_err(String::from)).collect()
                    }
                };
                let dark: Vec<PathBuf> = list("dark")?;
                let sources = match (given("file"), given("files"), given("document")) {
                    (Some(file), None, None) => import::read_sources(&[at(file)?], &dark),
                    (None, Some(_), None) => import::read_sources(&list("files")?, &dark),
                    (None, None, Some(_)) if !dark.is_empty() => {
                        return Err("`dark` goes with `file` or `files`".into());
                    }
                    (None, None, Some(document)) => {
                        let name = name.ok_or("a `document` needs a `name`")?;
                        if !document.is_object() {
                            return Err("`document` must be a DTCG object".into());
                        }
                        Ok(vec![import::Source {
                            name: format!("{name}.tokens.json"),
                            text: document.to_string(),
                            path: None,
                            dark: false,
                        }])
                    }
                    _ => return Err("pass one of `file`, `files` and `document`".into()),
                };
                let sources = sources.map_err(|e| e.to_string())?;
                let name = import::saved_name(&sources, name).map_err(|e| e.to_string())?;
                let root = self.project.root.clone();
                let written = import::imported_file(&name, &root);
                let replaced = written.exists();
                let paths = import::imported_files(&self.project, &name);
                let flag = |key: &str| req.get(key) == Some(&json!(true));
                let lost = |e: import::ImportError| match e {
                    import::ImportError::LosesEdits(_) => format!(
                        "{e}. See them with `check`, and replace them with `overwrite` if the user agrees"
                    ),
                    e => e.to_string(),
                };
                if flag("check") {
                    let report = import::import_sources(&name, &sources, &root, Replace::Check);
                    let report = report.map_err(lost)?;
                    return Ok(json!({
                        "file": rel(&root, &written),
                        "tokens": report.tokens,
                        "skipped": report.skipped,
                        "replaced": replaced,
                        "changes": report.changes,
                        "keepsDark": report.keeps_dark,
                    }));
                }
                let replace = match flag("overwrite") {
                    true => Replace::Always,
                    false => Replace::Safely,
                };
                let mut report = None;
                let added = self.guarded_paths(Reach::Project, paths, force, |p| {
                    let done = import::import_sources(&name, &sources, &root, replace);
                    report = Some(done.map_err(lost)?);
                    *p = Project::open(&root).map_err(|e| e.to_string())?;
                    Ok(())
                })?;
                let report = report.expect("the edit ran");
                let file = rel(&root, &written);
                let mut diagnostics = added;
                let dark = report.dark.map(|d| {
                    json!({
                        "file": rel(&root, &d.written),
                        "tokens": d.tokens,
                        "collection": d.collection,
                        "mode": d.mode,
                        "from": d.from,
                    })
                });
                let files = [
                    Some(file.as_str()),
                    dark.as_ref().and_then(|d| d["file"].as_str()),
                ];
                let about = |d: &Diagnostic| {
                    d.severity != Severity::Error
                        && d.file.as_deref().is_some_and(|f| files.contains(&Some(f)))
                };
                let found = validate_project_in_source(&self.project, &self.fonts);
                diagnostics.extend(found.into_iter().filter(about));
                let listed = &self.project.manifest.tokens;
                Ok(json!({
                    "file": file,
                    "tokens": report.tokens,
                    "skipped": report.skipped,
                    "replaced": replaced,
                    "changes": report.changes,
                    "dark": dark,
                    "keepsDark": report.keeps_dark,
                    "listedIn": report.listed_in.map(|f| rel(&root, &f)),
                    // `screens.json` can name the only token files to read.
                    "used": listed.is_empty() || listed.contains(&file) || self.project.modes.file.is_some(),
                    "diagnostics": diagnostics,
                }))
            }
            // Every string, with its translation and what is left to do
            // when there is a `locale`, which needs no file yet. `todo` lists
            // only those.
            "strings" => {
                let strings = &self.project.strings;
                let locale = match req.get("locale").filter(|l| !l.is_null()) {
                    Some(l) => Some(strings.writable(l.as_str().ok_or("`locale` must be text")?)?),
                    None => None,
                };
                let todo = req["todo"] == json!(true);
                if todo && locale.is_none() {
                    return Err("`todo` needs a `locale`".into());
                }
                let mut list = strings.list(locale.as_deref());
                list.retain(|e| !todo || e.todo.is_some());
                let uses = screens_core::strings::uses(&self.project);
                let list = list.iter().map(|e| {
                    let mut entry = json!(e);
                    entry["uses"] = json!(uses.get(&e.id).copied().unwrap_or(0));
                    entry
                });
                let list: Vec<Json> = list.collect();
                Ok(json!({ "sourceLocale": strings.source_locale, "strings": list }))
            }
            // Sets `strings`, an object of texts by id, in `locale` or else
            // the source language; null removes one. One undo step.
            "set_strings" => {
                let texts: BTreeMap<String, Option<String>> = by_id(req, "strings")?;
                let descriptions: BTreeMap<String, String> = by_id(req, "descriptions")?;
                if texts.is_empty() && descriptions.is_empty() {
                    return Err("give at least one string".into());
                }
                let locale = match req.get("locale").filter(|l| !l.is_null()) {
                    Some(l) => Some(l.as_str().ok_or("`locale` must be text")?),
                    None => None,
                };
                let files = edit::string_files(&self.project, locale).map_err(|e| e.to_string())?;
                self.guarded_paths(Reach::Project, files, force, |p| {
                    edit::set_strings(p, locale, &texts, &descriptions).map_err(|e| e.to_string())
                })?;
                Ok(json!({ "diagnostics": self.project.strings.check() }))
            }
            // Turns plain text into strings: `strings` is a list of
            // `{node, field, id}`, where `field` is `text` when left out. With
            // a `component` in place of a `screen`, the text is the
            // component's own, and `{prop, id}` is the default of a prop.
            // Gives a `token` a `value` of its own in one `mode` of a
            // `collection`, such as dark, or with null takes it away.
            "set_token_mode" => {
                let (token, collection, mode) = (s("token")?, s("collection")?, s("mode")?);
                let value = req.get("value").ok_or("missing `value`")?;
                let file = edit::token_mode_file(&self.project, token, collection, mode)
                    .map_err(|e| e.to_string())?;
                let mut diagnostics =
                    self.guarded_paths(Reach::Project, vec![file.clone()], force, |p| {
                        edit::set_token_mode(p, token, collection, mode, value)
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    })?;
                let file = rel(&screens_core::modes::tidy(&self.project.root), &file);
                let found = validate_project_in_source(&self.project, &self.fonts);
                diagnostics.extend(found.into_iter().filter(|d| {
                    d.severity != Severity::Error && d.file.as_deref() == Some(file.as_str())
                }));
                Ok(json!({ "file": file, "diagnostics": diagnostics }))
            }
            "extract_strings" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Extract {
                    node: Option<String>,
                    prop: Option<String>,
                    field: Option<String>,
                    id: String,
                }
                let given = |key: &str| req.get(key).is_some_and(|v| !v.is_null());
                let list: Vec<Extract> = serde_json::from_value(req["strings"].clone())
                    .map_err(|e| format!("`strings`: {e}"))?;
                if list.is_empty() {
                    return Err("give at least one string".into());
                }
                let mut files =
                    edit::string_files(&self.project, None).map_err(|e| e.to_string())?;
                if !given("component") {
                    let screen = s("screen")?;
                    let at = at?;
                    return self.guarded_files(screen, &files, force, |p| {
                        list.iter().try_for_each(|e| {
                            let node = match (&e.node, &e.prop) {
                                (Some(node), None) => node,
                                (_, Some(_)) => {
                                    return Err("`prop` is for a `component`; on a screen, give the instance as `node` and a `field` such as `props.label`".into());
                                }
                                (None, None) => return Err(format!("{}: missing `node`", e.id)),
                            };
                            let field = e.field.as_deref().unwrap_or("text");
                            edit::extract_string(p, screen, node, field, &e.id, at)
                                .map_err(|err| format!("{node}: {err}"))
                        })
                    });
                }
                let id = s("component")?;
                if given("screen") {
                    return Err("give a `screen` or a `component`, not both".into());
                }
                if given("breakpoint") {
                    return Err("components have no breakpoints; leave out `breakpoint`".into());
                }
                if state.is_some() {
                    return Err("components have no such states; leave out `state`".into());
                }
                let loaded = self.project.components.get(id);
                let loaded = loaded.ok_or_else(|| format!("component `{id}` does not exist"))?;
                files.push(self.project.root.join(&loaded.path));
                // Any screen may use the component, also through another one.
                self.guarded_paths(Reach::Project, files, force, |p| {
                    list.iter().try_for_each(|e| {
                        let (name, at) = match (&e.node, &e.prop, &e.field) {
                            (Some(node), None, field) => {
                                let field = field.as_deref().unwrap_or("text");
                                (node, edit::ComponentText::Layer { node, field })
                            }
                            (None, Some(prop), None) => (prop, edit::ComponentText::Prop(prop)),
                            (None, Some(_), Some(_)) => {
                                return Err(format!("{}: `field` goes with a `node`", e.id));
                            }
                            _ => return Err(format!("{}: give a `node` or a `prop`", e.id)),
                        };
                        edit::extract_component_string(p, id, at, &e.id)
                            .map_err(|err| format!("{name}: {err}"))
                    })
                })?;
                let mut diagnostics = validate_component(&self.project, id);
                diagnostics.extend(self.project.strings.check());
                Ok(json!({ "diagnostics": diagnostics }))
            }
            // Comments are part of the screen document, so they share its
            // undo history. `node` or `x`/`y` pin it; `author` is optional.
            "add_comment" => {
                let (screen, text) = (s("screen")?, s("text")?);
                let comment = screens_core::model::Comment {
                    id: String::new(),
                    node: req.get("node").and_then(Json::as_str).map(str::to_owned),
                    x: num("x"),
                    y: num("y"),
                    w: num("w"),
                    h: num("h"),
                    text: text.to_owned(),
                    author: req.get("author").and_then(Json::as_str).map(str::to_owned),
                    created: req.get("created").and_then(Json::as_str).map(str::to_owned),
                    resolved: false,
                    replies: Vec::new(),
                };
                let mut id = String::new();
                let mut reply = self.guarded(screen, true, |p| {
                    id = edit::add_comment(p, screen, comment).map_err(|e| e.to_string())?;
                    Ok(())
                })?;
                reply["comment"] = json!(id);
                Ok(reply)
            }
            "resolve_comment" => {
                let (screen, id) = (s("screen")?, s("comment")?);
                let resolved = req.get("resolved").and_then(Json::as_bool).unwrap_or(true);
                self.guarded(screen, true, |p| {
                    edit::resolve_comment(p, screen, id, resolved).map_err(|e| e.to_string())
                })
            }
            "reply_comment" => {
                let (screen, id, text) = (s("screen")?, s("comment")?, s("text")?);
                let reply = screens_core::model::Reply {
                    text: text.to_owned(),
                    author: req.get("author").and_then(Json::as_str).map(str::to_owned),
                    created: req.get("created").and_then(Json::as_str).map(str::to_owned),
                };
                self.guarded(screen, true, |p| {
                    edit::reply_comment(p, screen, id, reply).map_err(|e| e.to_string())
                })
            }
            "remove_comment" => {
                let (screen, id) = (s("screen")?, s("comment")?);
                self.guarded(screen, true, |p| {
                    edit::remove_comment(p, screen, id).map_err(|e| e.to_string())
                })
            }
            // Comments across the project, open ones only unless `all`.
            "comments" => {
                let all = req.get("all").and_then(Json::as_bool).unwrap_or(false);
                let only = req.get("screen").and_then(Json::as_str);
                let list: Vec<Json> = self
                    .project
                    .screens
                    .values()
                    .filter(|s| only.is_none_or(|id| id == s.doc.id))
                    .flat_map(|s| {
                        s.doc
                            .comments
                            .iter()
                            .filter(move |c| all || !c.resolved)
                            .map(move |c| json!({ "screen": s.doc.id, "comment": c }))
                    })
                    .collect();
                Ok(json!({ "comments": list }))
            }
            // What new screens can start from.
            "templates" => Ok(json!({ "templates": edit::templates(&self.project) })),
            // Makes an exploration the production screen it explores, or with
            // `asNew` a screen of its own, as one undo step. Refused while it
            // has any error, which can't be forced. `check` only says what
            // there is to fix.
            "promote" => {
                let id = s("screen")?;
                let flag = |key: &str| match req.get(key) {
                    None | Some(Json::Null) => Ok(false),
                    Some(v) => v.as_bool().ok_or(format!("`{key}` must be true or false")),
                };
                let (as_new, check) = (flag("asNew")?, flag("check")?);
                let (target, diagnostics) = check_promotion(&self.project, id, as_new, &self.fonts)
                    .map_err(|e| e.to_string())?;
                let replaces = self.project.is_production(&target);
                let errors: Vec<Diagnostic> = diagnostics
                    .iter()
                    .filter(|d| d.severity == Severity::Error)
                    .cloned()
                    .collect();
                if check {
                    // Replacing drops what was done to that screen since.
                    let changed = replaces && edit::explored_changed(&self.project, id);
                    return Ok(
                        json!({ "screen": target, "replaces": replaces, "replacedChanged": changed, "ready": errors.is_empty(), "diagnostics": diagnostics }),
                    );
                }
                if !errors.is_empty() {
                    let list: Vec<String> = errors.iter().map(|d| d.to_string()).collect();
                    let message = format!(
                        "`{id}` is not ready for production: fix {} error(s) first. This can't be forced.\n{}",
                        errors.len(),
                        list.join("\n")
                    );
                    self.rejected = errors;
                    return Err(message);
                }
                let root = &self.project.root;
                let mut paths = vec![
                    root.join("screens").join(format!("{target}.json")),
                    root.join(&self.project.screens[id].path),
                ];
                // The screen can take the exploration's place in a section.
                paths.extend(self.section_files());
                self.guarded_paths(Reach::Screen(&target), paths, false, |p| {
                    edit::promote(p, id, as_new)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })?;
                let mut reply = json!({ "screen": target, "file": self.project.screens[&target].path, "replaced": replaces });
                // The exploration's file is gone, so these name the new one.
                reply["diagnostics"] =
                    json!(validate_screen_with(&self.project, &target, &self.fonts));
                self.add_area(&target, &mut reply);
                Ok(reply)
            }
            // Creates a screen from a template, or with `from` a copy of
            // another screen, as one undo step. `area` is `production` unless
            // it says `exploration`. All but `id` and `name` are optional, and
            // so are those for an exploration made `from` a screen.
            "new_screen" => {
                let text = |key: &str| match req.get(key) {
                    None | Some(Json::Null) => Ok(None),
                    Some(v) => v.as_str().map(Some).ok_or(format!("`{key}` must be text")),
                };
                let (template, from) = (text("template")?, text("from")?);
                let area = match text("area")? {
                    None | Some("production") => Area::Production,
                    Some("exploration") => Area::Exploration,
                    Some(_) => return Err("`area` must be `production` or `exploration`".into()),
                };
                let next = match (from, area) {
                    (Some(from), Area::Exploration) => Some(
                        edit::next_exploration(&self.project, from).map_err(|e| e.to_string())?,
                    ),
                    _ => None,
                };
                let (id, name) = match (&next, text("id")?, text("name")?) {
                    (Some((id, name)), None, given) => (id.as_str(), given.unwrap_or(name)),
                    _ => (s("id")?, s("name")?),
                };
                let (width, height) = (num("width"), num("height"));
                let doc = match from {
                    Some(_) if template.is_some() => {
                        return Err("give `template` or `from`, not both".into());
                    }
                    Some(from) => {
                        edit::screen_from_copy(&self.project, from, id, name, area, width, height)
                    }
                    None => {
                        edit::screen_from_template(&self.project, template, id, name, width, height)
                    }
                }
                .map_err(|e| e.to_string())?;
                let file = self
                    .project
                    .root
                    .join(area.dir())
                    .join(format!("{id}.json"));
                if file.exists() {
                    return Err(format!("{}/{id}.json already exists", area.dir()));
                }
                let mut reply = self.guarded_files(id, &[file], force, |p| {
                    edit::write_new_screen(p, doc, area).map_err(|e| e.to_string())
                })?;
                reply["id"] = json!(id);
                reply["name"] = json!(name);
                Ok(reply)
            }
            "write_screen" => {
                // Saving it would delete the layers that were left out.
                if req["document"].get(part::PARTIAL).is_some() {
                    return Err("this document has only part of the screen, so writing it would delete the rest: read the whole screen, or change single layers instead".into());
                }
                let doc: Screen =
                    serde_json::from_value(req.get("document").cloned().unwrap_or(Json::Null))
                        .map_err(|e| format!("invalid screen document: {e}"))?;
                let id = doc.id.clone();
                self.guarded(&id, force, |p| {
                    edit::write_screen(p, doc).map_err(|e| e.to_string())
                })
            }
            "add_breakpoint" => {
                let (screen, name) = (s("screen")?, s("name")?);
                let (width, height) = (num("width"), num("height"));
                self.guarded(screen, force, |p| {
                    edit::add_breakpoint(p, screen, name, width, height).map_err(|e| e.to_string())
                })
            }
            "remove_breakpoint" => {
                let (screen, name) = (s("screen")?, s("name")?);
                self.guarded(screen, force, |p| {
                    edit::remove_breakpoint(p, screen, name).map_err(|e| e.to_string())
                })
            }
            // What a state says besides its look: `when`, `notNeeded`, `shown`
            // (another screen), `announce` and `focus`. Null removes one, and
            // those left out stay. Its look is edited with `state`.
            "set_state" => {
                let (screen, name) = (s("screen")?, s("name")?);
                let mut change = given_fields(req, &["when", "notNeeded", "announce", "focus"]);
                if let Some(shown) = req.get("shown") {
                    change.insert("screen".into(), shown.clone());
                }
                self.guarded(screen, force, |p| {
                    edit::set_state(p, screen, name, &change).map_err(|e| e.to_string())
                })
            }
            // Gives a state another name (`to`), and points what shows it to it.
            "rename_state" => {
                let (screen, name, to) = (s("screen")?, s("name")?, s("to")?);
                self.guarded(screen, force, |p| {
                    edit::rename_state(p, screen, name, to).map_err(|e| e.to_string())
                })
            }
            "remove_state" => {
                let (screen, name) = (s("screen")?, s("name")?);
                self.guarded(screen, force, |p| {
                    edit::remove_state(p, screen, name).map_err(|e| e.to_string())
                })
            }
            // Sets a `field` of a `component`'s layer, everywhere it is used.
            "set_component_field" => {
                let value = req.get("value").cloned().unwrap_or(Json::Null);
                let (id, node, field) = (s("component")?, s("node")?, s("field")?);
                let loaded = self.project.components.get(id);
                let loaded = loaded.ok_or_else(|| format!("component `{id}` does not exist"))?;
                let file = self.project.root.join(&loaded.path);
                if !force
                    && let Some(old) =
                        edit::replaced_reference(&self.project, id, node, field, &value)
                {
                    return Err(format!(
                        "`{field}` of `{node}` shows `{old}`, which plain text would replace everywhere the component is used. To change it in one place, set the instance's prop; to replace it, force it."
                    ));
                }
                self.guarded_paths(Reach::Project, vec![file], force, |p| {
                    edit::set_component_field(p, id, node, field, value).map_err(|e| e.to_string())
                })?;
                Ok(json!({ "diagnostics": validate_component(&self.project, id) }))
            }
            // How a `component` looks in the state `name`: `when`, `announce`,
            // `overrides` by layer and `variants`. Fields and layers left out
            // stay, and a layer given replaces what the state changed on it.
            "set_component_state" | "remove_component_state" => {
                let (id, name) = (s("component")?, s("name")?);
                let change = given_fields(req, &["when", "announce", "overrides", "variants"]);
                if cmd == "set_component_state" && change.is_empty() {
                    return Err("nothing to change; give `overrides`, or a `when`".into());
                }
                let loaded = self.project.components.get(id);
                let loaded = loaded.ok_or_else(|| format!("component `{id}` does not exist"))?;
                let file = self.project.root.join(&loaded.path);
                // Any screen may use the component, also through another one.
                self.guarded_paths(Reach::Project, vec![file], force, |p| {
                    if cmd == "set_component_state" {
                        edit::set_component_state(p, id, name, &change)
                    } else {
                        edit::remove_component_state(p, id, name)
                    }
                    .map_err(|e| e.to_string())
                })?;
                Ok(json!({ "diagnostics": validate_component(&self.project, id) }))
            }
            // What a control (`node`) does, changed like `set_state`, and
            // `screenNotes`, a list about the whole screen that replaces the
            // one there is.
            "set_behavior" => {
                let screen = s("screen")?;
                let node = req.get("node").and_then(Json::as_str);
                let change = given_fields(req, &["action", "goesTo", "shows", "rules", "notes"]);
                let notes: Option<Vec<String>> = match req.get("screenNotes") {
                    None => None,
                    Some(Json::Null) => Some(Vec::new()),
                    Some(notes) => Some(
                        serde_json::from_value(notes.clone())
                            .map_err(|_| "`screenNotes` must be a list of texts".to_owned())?,
                    ),
                };
                if node.is_none() && !change.is_empty() {
                    return Err(
                        "say which layer does it with `node`; use `screenNotes` for the whole screen"
                            .into(),
                    );
                }
                if change.is_empty() && notes.is_none() {
                    return Err("nothing to change".into());
                }
                self.guarded(screen, force, |p| {
                    if let Some(node) = node {
                        edit::set_layer_behavior(p, screen, node, &change)
                            .map_err(|e| e.to_string())?;
                    }
                    match notes {
                        Some(notes) => {
                            edit::set_behavior_notes(p, screen, notes).map_err(|e| e.to_string())
                        }
                        None => Ok(()),
                    }
                })
            }
            // Where each layout of a screen sits when all are shown at once.
            "board" => {
                // They change nothing here, but a typo in one is an error.
                modes?;
                locale?;
                Ok(json!({ "frames": self.board(s("screen")?)? }))
            }
            // Where each screen and section sits when all are shown at once.
            "all_screens" => Ok(json!(self.shown().all_screens())),
            "breakpoints" => {
                let (system, diagnostics) = system_breakpoints(&self.project);
                Ok(json!({ "breakpoints": system, "diagnostics": diagnostics }))
            }
            // Sets or clears (`color: null`) the project's canvas background
            // for `appearance` "light" (the default) or "dark". It is a
            // project setting, written straight to `screens.json`, not a
            // design edit, so it is not an undo step.
            "set_canvas_background" => {
                let manifest = [self.project.root.join(screens_core::project::MANIFEST_FILE)];
                self.check_not_waiting_for(&manifest)?;
                let dark = match req.get("appearance").and_then(Json::as_str) {
                    None | Some("light") => false,
                    Some("dark") => true,
                    Some(other) => return Err(format!("unknown appearance `{other}`")),
                };
                let color = match req.get("color") {
                    None | Some(Json::Null) => None,
                    Some(Json::String(css)) => {
                        if screens_core::Color::parse(css).is_none() {
                            return Err(format!("`{css}` is not a CSS color"));
                        }
                        Some(css.clone())
                    }
                    Some(_) => return Err("`color` must be a string or null".into()),
                };
                let canvas = &mut self.project.manifest.canvas;
                if dark {
                    canvas.background_dark = color;
                } else {
                    canvas.background = color;
                }
                self.project.save_manifest().map_err(|e| e.to_string())?;
                self.synced(&manifest);
                Ok(json!({}))
            }
            // A CSS color as the sRGB hex the canvas draws, for swatches.
            "parse_color" => {
                let css = s("css")?;
                let color = screens_core::Color::parse(css)
                    .ok_or_else(|| format!("`{css}` is not a CSS color"))?;
                Ok(json!({ "hex": color.to_hex() }))
            }
            // Moves a screen in the project's screen order (screens.json).
            "reorder_screen" => {
                let id = s("screen")?;
                let index = req
                    .get("index")
                    .and_then(Json::as_u64)
                    .ok_or("`index` must be a whole number")? as usize;
                let manifest = self.project.root.join(screens_core::project::MANIFEST_FILE);
                self.guarded_files(id, &[manifest], true, |p| {
                    edit::reorder_screen(p, id, index).map_err(|e| e.to_string())
                })
            }
            // Moves a screen to `index` in a `section`, or outside them all
            // when that is null: its section and its place, as one undo step.
            "place_screen" => {
                let id = s("screen")?;
                let section = match req.get("section") {
                    Some(Json::Null) => None,
                    Some(Json::String(section)) => Some(section.as_str()),
                    _ => return Err("`section` must be a section's id, or null".into()),
                };
                let index = req
                    .get("index")
                    .and_then(Json::as_u64)
                    .ok_or("`index` must be a whole number")? as usize;
                self.guarded_sections(None, |p| {
                    edit::place_screen(p, id, section, index).map_err(|e| e.to_string())
                })?;
                Ok(section.map_or_else(|| json!({ "section": null }), |s| self.section_reply(s)))
            }
            // Makes a section with a `name` and `screens`, which leave any
            // section they were in. `id` comes from the name when left out.
            // The rest is as in `set_section`.
            "new_section" => {
                let mut change = section_change(req)?;
                change.add = by_id(req, "screens")?;
                let id = match req.get("id") {
                    None | Some(Json::Null) => None,
                    Some(id) => Some(id.as_str().ok_or("`id` must be text")?),
                };
                // Tried first without writing, for the id and so the file.
                let id = edit::new_section(&mut self.project.detached(), id, &change)
                    .map_err(|e| e.to_string())?;
                let dir = self.project.root.join(screens_core::project::SECTIONS_DIR);
                let file = dir.join(format!("{id}.json"));
                self.guarded_sections(Some(file), |p| {
                    let made = edit::new_section(p, Some(&id), &change);
                    made.map(|_| ()).map_err(|e| e.to_string())
                })?;
                Ok(self.section_reply(&id))
            }
            // Changes what is given: `name`, `columns` (null to clear), screens
            // to `add` and `remove`, `notes` by id (null to delete one), and
            // an `addNote` that gets an id of its own.
            "set_section" => {
                let (id, change) = (s("section")?, section_change(req)?);
                self.guarded_sections(None, |p| {
                    edit::set_section(p, id, &change).map_err(|e| e.to_string())
                })?;
                Ok(self.section_reply(id))
            }
            // Moves its screens together in the screen order (screens.json).
            "reorder_section" => {
                let id = s("section")?;
                let index = req
                    .get("index")
                    .and_then(Json::as_u64)
                    .ok_or("`index` must be a whole number")? as usize;
                self.guarded_sections(None, |p| {
                    edit::reorder_section(p, id, index).map_err(|e| e.to_string())
                })?;
                Ok(self.section_reply(id))
            }
            // Its screens stay in the project.
            "remove_section" => {
                let id = s("section")?;
                self.guarded_sections(None, |p| {
                    edit::remove_section(p, id).map_err(|e| e.to_string())
                })?;
                Ok(json!({ "removed": id }))
            }
            // Turns the `strictTokens` rule on or off in screens.json.
            "set_strict_tokens" => {
                let on = req
                    .get("on")
                    .and_then(Json::as_bool)
                    .ok_or("`on` must be true or false")?;
                let manifest = [self.project.root.join(screens_core::project::MANIFEST_FILE)];
                self.check_not_waiting_for(&manifest)?;
                self.project.manifest.rules.strict_tokens = on;
                self.project.save_manifest().map_err(|e| e.to_string())?;
                self.synced(&manifest);
                Ok(json!({}))
            }
            // What the design system needs for another `platform`: with
            // `changes`, a list of ids, only those. `add_platform` makes the
            // changes, as one undo step.
            "plan_platform" | "add_platform" => {
                let platform: Platform = serde_json::from_value(req["platform"].clone())
                    .map_err(|e| format!("`platform`: {e}"))?;
                let only: Option<Vec<String>> = serde_json::from_value(req["changes"].clone())
                    .map_err(|e| format!("`changes`: {e}"))?;
                let only = only.as_deref();
                let plan = setup::plan_platform(&self.project, platform, only, &self.fonts)
                    .map_err(|e| e.to_string())?;
                let mut reply = json!(plan);
                if cmd == "add_platform" {
                    let applied = plan.changes.iter().any(|c| c.included);
                    if applied {
                        let files = setup::platform_files(&self.project);
                        self.guarded_paths(Reach::Project, files, false, |p| {
                            setup::add_platform(p, platform, only).map_err(|e| e.to_string())
                        })?;
                    }
                    reply["applied"] = json!(applied);
                }
                Ok(reply)
            }
            // What using the library at `path` would do, or none when that is
            // null. The others do it, as one undo step.
            "plan_library" | "attach_library" | "detach_library" => {
                let path = match req.get("path") {
                    _ if cmd == "detach_library" => None,
                    None | Some(Json::Null) if cmd == "plan_library" => None,
                    _ => Some(s("path")?),
                };
                let plan = library::plan_library(&self.project, path, &self.fonts)
                    .map_err(|e| e.to_string())?;
                if cmd != "plan_library" {
                    let manifest = self.project.root.join(screens_core::project::MANIFEST_FILE);
                    self.guarded_paths(Reach::Project, vec![manifest], force, |p| {
                        library::set_library(p, path).map_err(|e| e.to_string())
                    })?;
                }
                Ok(json!(plan))
            }
            "undo" => self.step_history(true),
            "redo" => self.step_history(false),
            // The editable source of a screen, exactly as stored.
            "document" => {
                let id = s("screen")?;
                let loaded = self
                    .project
                    .screens
                    .get(id)
                    .ok_or_else(|| format!("screen `{id}` does not exist"))?;
                let mut reply = json!({ "file": loaded.path, "document": loaded.doc });
                self.add_area(id, &mut reply);
                Ok(reply)
            }
            "component" => {
                let id = s("component")?;
                let loaded = self
                    .project
                    .components
                    .get(id)
                    .ok_or_else(|| format!("component `{id}` does not exist"))?;
                let mut reply = json!({ "file": loaded.path, "document": loaded.doc });
                // The file has them by name, which doesn't say which one wins.
                if !loaded.doc.states.is_empty() {
                    reply["stateOrder"] = json!(component_states::in_order(&loaded.doc));
                }
                Ok(reply)
            }
            "component_usages" => {
                let uses = component_usages(&self.project, s("component")?);
                Ok(json!({ "uses": uses.map_err(|e| e.to_string())? }))
            }
            // A picture of a component and its variants or, with `in`, `id`,
            // `layer` and `through` from `component_usages`, of one use.
            "component_preview" => {
                let (component, modes, locale) = (s("component")?, modes?, locale?);
                let shown = self.shown();
                let preview = match req.get("in").filter(|v| !v.is_null()) {
                    None => {
                        preview_component(shown, component, &modes, locale.as_deref(), &self.fonts)?
                    }
                    Some(kind) => {
                        let at = UsedAt {
                            kind: serde_json::from_value(kind.clone())
                                .map_err(|_| "`in` must be screen, component or template")?,
                            id: s("id")?,
                            layer: s("layer")?,
                            through: req.get("through").and_then(Json::as_str),
                        };
                        preview_use(
                            shown,
                            component,
                            &at,
                            &modes,
                            locale.as_deref(),
                            &self.fonts,
                        )?
                    }
                };
                let (width, height) = (preview.screen.width, preview.screen.height);
                // Sharp enough to read, without a huge image.
                let largest = 4000.0 / width.max(height).max(1.0);
                let opts = RenderOptions {
                    scale: n("scale").unwrap_or(1.0).min(largest) as f32,
                    assets_root: self.project.root.clone(),
                };
                let png = self
                    .fonts
                    .render_png(&display_list(&preview.screen), &opts)
                    .map_err(|e| e.to_string())?;
                use base64::Engine;
                Ok(json!({
                    "png": base64::engine::general_purpose::STANDARD.encode(png),
                    "width": width,
                    "height": height,
                    "layout": preview.layout,
                    "marks": preview.marks,
                }))
            }
            // Values are those in `modes`, or else each collection's default.
            // A row's own `modes` are the ones that change the token.
            // With `field`, only the tokens a picker for that field offers,
            // those scoped to it first. Each row's `fields` lists where it is
            // offered, and `scopes` what its file says, when it says.
            "tokens" => {
                let t = self.project.tokens_in(&modes?);
                let paths: Vec<&String> = match req.get("field").and_then(Json::as_str) {
                    None => t.tokens.keys().collect(),
                    Some(field) => t
                        .for_field(field)
                        .ok_or_else(|| {
                            let fields: Vec<&str> = screens_core::tokens::SCOPES
                                .iter()
                                .flat_map(|s| s.fields.iter().copied())
                                .collect();
                            format!(
                                "`{field}` takes no scoped tokens; fields are {}",
                                fields.join(", ")
                            )
                        })?
                        .into_iter()
                        .map(|token| &token.path)
                        .collect(),
                };
                let rows: Vec<Json> = paths
                    .into_iter()
                    .map(|path| token_row(&self.project, &t, path))
                    .collect();
                Ok(json!({ "tokens": rows }))
            }
            // Everything about one token. `token` is as in `tokens`, with where
            // its value comes from; `collections` has it in each mode that can
            // make a difference, with the other collections as in `modes`.
            "token" => {
                let (path, modes) = (s("token")?, modes?);
                let p = &self.project;
                let at = |modes: &Modes| {
                    let t = p.tokens_in(modes);
                    design_system::token_at(p, &t, path).map(|at| {
                        let mut row = token_row(p, &t, path);
                        merge_into(&mut row, json!(at));
                        row
                    })
                };
                let mut token = at(&modes)
                    .ok_or_else(|| format!("token `{path}` does not exist in these modes"))?;
                let tokens = p.tokens_in(&modes);
                token["description"] = json!(tokens.get(path).and_then(|t| t.description.as_ref()));
                let collections: Vec<Json> = design_system::token_modes(p, path, &modes)
                    .into_iter()
                    .map(|(name, each)| {
                        let values: Vec<Json> = each
                            .iter()
                            .map(|modes| json!({ "mode": modes[&name], "token": at(modes) }))
                            .collect();
                        json!({ "name": name, "values": values })
                    })
                    .collect();
                let mut reply = json!({ "token": token, "collections": collections });
                merge_into(&mut reply, json!(design_system::token_usages(p, path)));
                Ok(reply)
            }
            // The step of a field's scale nearest to a raw size, or the next
            // or previous one, for drags and keyboard steps. With `none`,
            // zero without a token (leaving the field out) is a step too.
            "snap" => {
                let (field, value) = (s("field")?, n("value")?);
                let kind = screens_core::tokens::field_scope(field).map(|s| s.kind);
                if kind != Some("dimension") {
                    return Err(format!("`{field}` is not a size that takes tokens"));
                }
                let none = req.get("none").and_then(Json::as_bool).unwrap_or(false);
                let t = self.project.tokens_in(&modes?);
                let step = match req.get("step").and_then(Json::as_str) {
                    None => match req.get("reach").and_then(Json::as_f64) {
                        Some(reach) => Some(t.sticky_step(field, value, none, reach)),
                        None => t.nearest_step(field, value, none),
                    },
                    Some("next") => t.next_step(field, value, true, none),
                    Some("previous") => t.next_step(field, value, false, none),
                    Some(_) => return Err("`step` must be `next` or `previous`".into()),
                };
                Ok(json!({
                    "snap": step.map(|step| json!({
                        "token": step.token.map(|t| &t.path),
                        "reference": step.token.map(|t| format!("{{{}}}", t.path)),
                        "value": step.value,
                    })),
                    "tokens": !t.steps(field, none).is_empty(),
                }))
            }
            // A path's anchors and handles in screen points; null for any
            // other layer.
            "path" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let (resolved, _) = self.resolve(screen, bp, state, &modes?, locale?.as_deref())?;
                let path = shown_layer(&resolved, node)?.path.as_ref();
                Ok(json!({ "path": path.map(|p| json!({ "subpaths": p.data.subpaths })) }))
            }
            // Draws a new path. `node` has its id and look; the shape is in
            // screen points. In auto layout, the layout places it.
            "add_path" => {
                let screen = s("screen")?;
                let mut node = req.get("node").cloned().unwrap_or(Json::Null);
                node["type"] = json!("path");
                if let Some(slot) = slot_in(req)? {
                    node["slot"] = json!(slot);
                }
                let node: Node =
                    serde_json::from_value(node).map_err(|e| format!("invalid node: {e}"))?;
                let data = drawn_path(req)?;
                let parent = req.get("parent").and_then(Json::as_str);
                let index = req.get("index").and_then(Json::as_u64).map(|i| i as usize);
                let at = at?;
                let resolved = self.resolve_for_edit(screen, at, bp, locale?.as_deref())?;
                self.guarded(screen, force, |p| {
                    edit::add_path(p, screen, &resolved, parent, index, node, &data, at)
                        .map_err(|e| e.to_string())
                })
            }
            // Changes a path's points. Replies with the points to select.
            "edit_path" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let edits = path_edits(req)?;
                let at = at?;
                let resolved = self.resolve_for_edit(screen, at, bp, locale?.as_deref())?;
                let mut points = Vec::new();
                let mut reply = self.guarded(screen, force, |p| {
                    points = edit::edit_path_at(p, screen, &resolved, node, &edits, at)
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })?;
                reply["points"] = json!(points);
                Ok(reply)
            }
            // A layer's type is shared by the base design and every
            // breakpoint, so these two change all of them.
            "convert_to_path" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let (resolved, _) = self.resolve(screen, None, None, &Modes::new(), None)?;
                self.guarded(screen, force, |p| {
                    edit::convert_to_path(p, screen, &resolved, node).map_err(|e| e.to_string())
                })
            }
            "combine" => {
                let screen = s("screen")?;
                let nodes: Vec<String> =
                    serde_json::from_value(req.get("nodes").cloned().unwrap_or(Json::Null))
                        .map_err(|_| "`nodes` must be a list of node ids".to_owned())?;
                let op: BooleanOp = serde_json::from_value(
                    req.get("op").cloned().unwrap_or(Json::Null),
                )
                .map_err(|_| "`op` must be `union`, `subtract`, `intersect` or `exclude`")?;
                let (resolved, _) = self.resolve(screen, None, None, &Modes::new(), None)?;
                // The edit borrows the session, so it needs an engine of its own.
                let engine = SkiaRasterRenderer::new();
                let mut kept = String::new();
                let mut reply = self.guarded(screen, force, |p| {
                    kept = edit::combine_nodes(p, screen, &resolved, &nodes, op, &engine)
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })?;
                reply["node"] = json!(kept);
                Ok(reply)
            }
            // Adds an SVG file's text (`svg`) as a frame of path layers.
            // `warnings` says what it had that layers can't show.
            "import_svg" => {
                let (screen, id) = (s("screen")?, s("id")?);
                let text = |key: &str| req.get(key).and_then(Json::as_str).map(str::to_owned);
                let children = &self
                    .project
                    .screen(screen)
                    .ok_or_else(|| format!("screen `{screen}` does not exist"))?
                    .doc
                    .children;
                let imported = svg::import(
                    s("svg")?,
                    &svg::ImportOptions {
                        id: id.to_owned(),
                        name: text("name"),
                        label: text("label"),
                        ink: text("ink"),
                        tokens: &self.project.tokens,
                        taken: &|id| find_node(children, id, None).is_some(),
                    },
                )?;
                let mut node = imported.node;
                node.slot = slot_in(req)?.map(str::to_owned);
                node.x = num("x").map(Into::into);
                node.y = num("y").map(Into::into);
                let parent = req.get("parent").and_then(Json::as_str);
                let index = req.get("index").and_then(Json::as_u64).map(|i| i as usize);
                let mut reply = self.guarded(screen, force, |p| {
                    edit::insert_node_at(p, screen, parent, index, node, at?)
                        .map_err(|e| e.to_string())
                })?;
                reply["warnings"] = json!(imported.warnings);
                Ok(reply)
            }
            // A screen, or one layer (`node`), as SVG: in the reply, or
            // written to `path`.
            "export_svg" => {
                let (resolved, _) =
                    self.resolve(s("screen")?, bp, state, &modes?, locale?.as_deref())?;
                let root = &self.project.root;
                let out = match req.get("node").and_then(Json::as_str) {
                    None => svg::export_screen(&resolved, &self.fonts, root),
                    Some(id) => svg::export_layer(shown_layer(&resolved, id)?, &self.fonts, root),
                };
                match req.get("path").and_then(Json::as_str) {
                    None => Ok(json!({ "svg": out })),
                    Some(path) => {
                        std::fs::write(path, out).map_err(|e| format!("writing {path}: {e}"))?;
                        Ok(json!({ "written": path }))
                    }
                }
            }
            // An auto layout frame's gap and padding in points, and where its
            // gaps are on the screen; null for any other layer.
            "spacing" => {
                let (screen, node) = (s("screen")?, s("node")?);
                let (resolved, _) = self.resolve(screen, bp, state, &modes?, locale?.as_deref())?;
                Ok(json!({ "spacing": shown_layer(&resolved, node)?.spacing }))
            }
            // Picks up edits made by agents, the CLI or git; each becomes one
            // undo step. `outside` describes it (its files) when one was
            // recorded. With `track`, this session also keeps what
            // `outside_changes` needs. Nothing is compared here, as apps ask
            // this all the time. With `later`, changed files are not read here:
            // `pending` says to read them on another thread, with their
            // `fonts` or not (see `Reading`), and hand them to `take`.
            "reload_if_changed" => {
                let flag = |key: &str| req.get(key).and_then(Json::as_bool).unwrap_or(false);
                self.tracking |= flag("track");
                if self.held {
                    // Git may be halfway through them.
                    return Ok(json!({ "changed": false, "outside": null, "pending": false }));
                }
                if flag("later") {
                    return Ok(self.look());
                }
                self.absorb_outside_changes()?;
                Ok(self.outside_change())
            }
            // Before a git command that uses the project's files runs through
            // `remote_command`: from here until `release_files`, edits are
            // refused and nothing is read. Not while files that changed are
            // yet to be read: the reply then says `pending`, like
            // `reload_if_changed` with `later`, and the app tries again.
            "hold_files" => {
                if self.held {
                    return Err(HELD.into());
                }
                let reply = self.look();
                self.held = !self.waiting;
                Ok(reply)
            }
            // After it. When it worked, `landed` says what it did to the files:
            // `edit` for a discard, `commit` for a switch or pull. While the
            // reply says `pending`, they are held until `take` has them.
            "release_files" => {
                self.landed = match req.get("landed") {
                    None | Some(Json::Null) => None,
                    Some(v) => Some(
                        serde_json::from_value(v.clone())
                            .map_err(|_| "`landed` must be `edit` or `commit`")?,
                    ),
                };
                if self.landed.is_none() {
                    self.held = false;
                    return Ok(json!({ "changed": false, "outside": null, "pending": false }));
                }
                let mut reply = self.look();
                if !self.waiting {
                    self.let_go();
                    reply["changed"] = json!(true);
                }
                Ok(reply)
            }
            // What outside changes did to the design since the person last
            // looked, as one group: every one since the group began, until an
            // edit in the app or `close_outside`. With `budget`, in
            // milliseconds, it stops early with `done: false`, to call again.
            "outside_changes" => {
                let budget = num("budget").map(|ms| Duration::from_secs_f64(ms.max(0.0) / 1000.0));
                Ok(self.outside_reply(budget))
            }
            // The layers of one screen to point out, as it is shown.
            "outside_layers" => {
                let (screen, modes, locale) = (s("screen")?, modes?, locale?);
                let mut layers = self.outside_group(req)?.marks(screen, place, &modes);
                // They were found in the source language. In another, layers
                // can be somewhere else.
                if locale.is_some() {
                    let (shown, _) = self.resolve(screen, bp, state, &modes, locale.as_deref())?;
                    let rects: HashMap<_, _> = shown
                        .walk()
                        .into_iter()
                        .map(|(n, _)| (n.id.as_str(), n.rect))
                        .collect();
                    for layer in layers.iter_mut().filter(|l| l.state != LayerState::Removed) {
                        if let Some(rect) = rects.get(layer.id.as_str()) {
                            layer.rect = *rect;
                        }
                    }
                }
                Ok(json!({ "layers": layers }))
            }
            // The person has seen the group, so the next outside change
            // starts another. Writes nothing.
            "close_outside" => {
                self.outside_group(req)?.close();
                Ok(json!({}))
            }
            // Undoes the group's steps, if nothing was done since. `steps` is
            // how many the person was shown.
            "undo_outside" => self.undo_outside(req),
            // A PNG for agents to look at, returned as base64. With a
            // `textScale`, `textProblems` is the text that doesn't fit then.
            "render" => {
                let id = s("screen")?;
                let larger = match req.get("textScale") {
                    None | Some(Json::Null) => 1.0,
                    Some(v) => text_scale(v.as_f64().ok_or("`textScale` must be a number")?)?,
                };
                let locale = locale?;
                let view = View {
                    breakpoint: bp,
                    state,
                    modes: modes?,
                    locale: locale.as_deref(),
                    text_scale: larger,
                };
                let (resolved, _) = resolve_view(self.shown(), id, &view, &self.fonts)
                    .map_err(|e| e.to_string())?;
                let unfit = check_scaled_text(&resolved, &self.fonts);
                let opts = RenderOptions {
                    scale: n("scale").unwrap_or(1.0) as f32,
                    assets_root: self.project.root.clone(),
                };
                let png = self
                    .fonts
                    .render_png(&display_list(&resolved), &opts)
                    .map_err(|e| e.to_string())?;
                use base64::Engine;
                let mut reply =
                    json!({ "png": base64::engine::general_purpose::STANDARD.encode(png) });
                if larger != 1.0 {
                    reply["textProblems"] = json!(unfit);
                }
                Ok(reply)
            }
            // Screenshots of the whole project for review and handoff. A
            // relative `dir` is inside the project folder.
            "export" => {
                let dir = PathBuf::from(
                    req.get("dir")
                        .and_then(Json::as_str)
                        .unwrap_or("screenshots"),
                );
                let screens = match req.get("screens") {
                    None | Some(Json::Null) => Vec::new(),
                    Some(Json::Array(a)) => a
                        .iter()
                        .map(|v| {
                            v.as_str()
                                .map(str::to_owned)
                                .ok_or("`screens` lists screen ids")
                        })
                        .collect::<Result<_, _>>()?,
                    Some(_) => return Err("`screens` must be a list of screen ids".into()),
                };
                let flag = |key: &str, default: bool| {
                    req.get(key).and_then(Json::as_bool).unwrap_or(default)
                };
                let opts = ExportOptions {
                    dir: self.project.root.join(dir),
                    screens,
                    scale: n("scale").unwrap_or(2.0) as f32,
                    breakpoints: flag("breakpoints", true),
                    state: state.map(str::to_owned),
                    all_states: flag("allStates", false),
                    modes: modes_as_typed(req.get("modes"))?,
                    all_modes: flag("allModes", false),
                    locale: locale?,
                    all_locales: flag("allLocales", false),
                    text_scale: match req.get("textScale") {
                        None | Some(Json::Null) => None,
                        Some(v) => Some(v.as_f64().ok_or("`textScale` must be a number")?),
                    },
                    add_text_scales: match req.get("addTextScales") {
                        None | Some(Json::Null) => Vec::new(),
                        Some(v) => v
                            .as_array()
                            .and_then(|a| a.iter().map(Json::as_f64).collect())
                            .ok_or("`addTextScales` must be a list of numbers")?,
                    },
                    a11y: flag("a11y", false),
                };
                let report =
                    export(&self.project, &mut self.fonts, &opts).map_err(|e| e.to_string())?;
                Ok(serde_json::to_value(report).map_err(|e| e.to_string())?)
            }
            "git_status" => status_reply(&self.project.root, self.backups().as_deref()),
            "git_prepare" => prepare_reply(&self.project.root),
            // Which repository a project with local history uses, now that
            // it is inside another one: `switch` to that one, `keep` its own,
            // decide `later`, or `restore` its own after a switch.
            "git_choose" => {
                let reply = choose_reply(&self.project.root, self.backups(), req)?;
                // Commits from the other repository are no longer there.
                self.committed = None;
                self.two_commits = None;
                self.reviewed = None;
                Ok(reply)
            }
            // The person has seen that a sync service has the project.
            "git_told_synced" => told_synced_reply(&self.project.root),
            "git_diff" => {
                let (repo, path) = (self.repo()?, s("path")?);
                let diff = match req.get("commits") {
                    Some(commits) => {
                        let (before, after) = Self::commit_pair(commits)?;
                        repo.diff_between(&before, &after, path)
                    }
                    None => repo.diff(path),
                };
                let diff = diff.map_err(|e| e.to_string())?;
                Ok(json!({ "diff": diff }))
            }
            // Every screen that changed or looks different since the last
            // commit, including those only a token or component changed.
            // With `commits`, between those, with the changed `files` and how
            // many `others` in the repo are not the project's.
            "git_screens" => {
                if let Some(commits) = req.get("commits") {
                    let screens =
                        self.review_commits(commits, &Modes::new(), |r, _| Ok(r.screens()))?;
                    let two = self.two_commits.as_ref().expect("just compared");
                    return Ok(
                        json!({ "screens": screens, "files": two.changes, "others": two.others }),
                    );
                }
                let state = self.review_state()?;
                if let Some((at, reply)) = &self.reviewed
                    && *at == state
                {
                    return Ok(reply.clone());
                }
                let screens = self.review(&Modes::new(), |r, _| Ok(r.screens()))?;
                let reply = json!({ "commit": self.committed_hash(), "screens": screens });
                self.reviewed = Some((state, reply.clone()));
                Ok(reply)
            }
            // One screen (by its file's `path`, now or then) at the last
            // commit and now, at `breakpoint` and in `modes`, with the layers
            // that differ. With `commits`, two commits instead.
            "git_compare" => {
                let (path, modes) = (s("path")?, modes?);
                let compare = |r: &Review, _: &SkiaRasterRenderer| {
                    r.compare(path, place).map_err(|e| e.to_string())
                };
                let (compared, commit) = match req.get("commits") {
                    Some(commits) => (self.review_commits(commits, &modes, compare)?, None),
                    None => {
                        let compared = self.review(&modes, compare)?;
                        (compared, self.committed_hash())
                    }
                };
                let mut reply = serde_json::to_value(compared).map_err(|e| e.to_string())?;
                reply["commit"] = json!(commit);
                Ok(reply)
            }
            // One side of `git_compare`, `version` "before" or "after", as a
            // PNG in base64.
            "git_render" => {
                let (path, modes) = (s("path")?, modes?);
                let which = match s("version")? {
                    "before" => Which::Before,
                    "after" => Which::After,
                    other => return Err(format!("unknown version `{other}`")),
                };
                let scale = n("scale").unwrap_or(1.0) as f32;
                let draw = |r: &Review, fonts: &SkiaRasterRenderer| {
                    let (screen, root) =
                        r.version(path, place, which).map_err(|e| e.to_string())?;
                    let opts = RenderOptions {
                        scale,
                        assets_root: root.to_path_buf(),
                    };
                    fonts
                        .png(&display_list(&screen), &opts)
                        .map_err(|e| e.to_string())
                };
                let png = match req.get("commits") {
                    Some(commits) => self.review_commits(commits, &modes, draw)?,
                    None => self.review(&modes, draw)?,
                };
                use base64::Engine;
                Ok(json!({ "png": base64::engine::general_purpose::STANDARD.encode(png) }))
            }
            // Commits every change in the project folder.
            "git_commit" => commit_reply(&self.project.root, req),
            // Puts the listed files (or, without `paths`, every changed
            // file) back as they are in the last commit. Apps pick the
            // result up like any outside change, with `reload_if_changed`.
            "git_discard" => {
                let reply = discard_reply(&self.project.root, req)?;
                // Done in the app, so it is an undo step like an outside
                // change, but nothing to tell the person about.
                self.absorb_outside_changes()?;
                self.outside = None;
                Ok(reply)
            }
            "git_branches" => branches_reply(&self.project.root),
            // Both reload the project here, so a switch is not picked up as
            // an outside change.
            "git_switch" => {
                let reply = switch_reply(&self.project.root, req)?;
                self.moved_to_commit()?;
                Ok(reply)
            }
            "git_create_branch" => {
                let reply = create_branch_reply(&self.project.root, req)?;
                self.moved_to_commit()?;
                Ok(reply)
            }
            // Brings in what `git_fetch` got (see `remote_command`). When a
            // person has to pick between the two sides, nothing changes and
            // the reply has the `conflicts`; send the picks as `resolve`.
            "git_pull" => {
                let reply = pull_reply(&self.project.root, req)?;
                if reply.get("conflicts").is_none() {
                    self.moved_to_commit()?;
                }
                Ok(reply)
            }
            "export_png" => {
                let id = s("screen")?;
                let (resolved, _) = self.resolve(id, bp, state, &modes?, locale?.as_deref())?;
                let list = display_list(&resolved);
                let opts = RenderOptions {
                    scale: n("scale").unwrap_or(2.0) as f32,
                    assets_root: self.project.root.clone(),
                };
                let png = self
                    .fonts
                    .render_png(&list, &opts)
                    .map_err(|e| e.to_string())?;
                let out = PathBuf::from(s("path")?);
                std::fs::write(&out, png).map_err(|e| e.to_string())?;
                Ok(json!({ "written": out }))
            }
            other => Err(format!("unknown command `{other}`")),
        }
    }
}

/// The design's files and their bytes: what an outside change can be
/// undone over. Other JSON the fingerprint watches (such as an export's
/// `index.json`) still reloads the project, but is not an undo step.
///
/// `known` and `seen` are the last snapshot and listing: a file that is the
/// same since is not read again, as it may have to be downloaded. One written
/// in the last seconds is, as some disks keep times too coarse to tell.
fn snapshot(
    root: &Path,
    files: &[Stamp],
    known: &[(PathBuf, Vec<u8>)],
    seen: &[Stamp],
) -> Vec<(PathBuf, Vec<u8>)> {
    let settled = SystemTime::now() - Duration::from_secs(2);
    files
        .iter()
        .filter(|(path, ..)| is_design_file(root, path))
        .filter_map(|file| {
            let path = &file.0;
            let same = file.1 < settled && seen.binary_search(file).is_ok();
            let kept = known.iter().find(|(p, _)| same && p == path);
            let bytes = match kept {
                Some((_, bytes)) => bytes.clone(),
                None => std::fs::read(path).ok()?,
            };
            Some((path.clone(), bytes))
        })
        .collect()
}

fn is_design_file(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut parts = rel.components();
    match (parts.next(), parts.next()) {
        (Some(_), None) => true,
        (Some(dir), Some(_)) => DESIGN_DIRS.iter().any(|d| dir.as_os_str() == *d),
        _ => false,
    }
}

/// A project read from the disk apart from any session, so on any thread. A
/// file can take long, such as one a synced folder has to download first.
pub struct Reading {
    /// The files as listed before any was read.
    seen: Vec<Stamp>,
    project: Result<Project, String>,
    files: Vec<(PathBuf, Vec<u8>)>,
    fonts: Option<SkiaRasterRenderer>,
}

impl Reading {
    /// Reads the project in `root`, and its fonts when those changed.
    pub fn new(root: &Path, fonts: bool) -> Reading {
        let seen = project_files(root, library_folder(root).as_deref());
        Reading {
            project: Project::open(root).map_err(|e| e.to_string()),
            files: snapshot(root, &seen, &[], &[]),
            seen,
            fonts: fonts.then(|| SkiaRasterRenderer::for_project(root)),
        }
    }
}

/// Reads the files in `assets/`, the library's too, once, so drawing them later doesn't wait for a
/// download.
pub(crate) fn fetch_assets(root: &Path) {
    let mut stack = vec![root.join("assets")];
    stack.extend(library_folder(root).map(|l| l.join("assets")));
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => drop(std::fs::read(e.path())),
                _ => {}
            }
        }
    }
}

const HELD: &str = "git is working on the project's files; try again in a moment";

const STILL_READING: &str =
    "files changed outside the app are still being read; try again in a moment";

/// A file's path, when it was last modified, and its size.
type Stamp = (PathBuf, SystemTime, u64);

fn stamp(path: PathBuf, meta: Option<&std::fs::Metadata>) -> Stamp {
    let modified = meta.and_then(|m| m.modified().ok());
    let size = meta.map_or(0, |m| m.len());
    (path, modified.unwrap_or(SystemTime::UNIX_EPOCH), size)
}

/// The JSON and string files in a project folder and one or two levels below it, sorted,
/// with when each was last modified and its size. The library's design files
/// are among them, so that a change there is seen, but they are not
/// [design files](is_design_file) here, so it is not an undo step.
fn project_files(root: &Path, library: Option<&Path>) -> Vec<Stamp> {
    let mut stack = vec![root.to_path_buf()];
    let mut entries = Vec::new();
    for path in library.map(library_files).unwrap_or_default() {
        let meta = path.metadata().ok();
        entries.push(stamp(path, meta.as_ref()));
    }
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in read.flatten() {
            let path = e.path();
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') || name == "target" || name == "node_modules"
            {
                continue;
            }
            if path.is_dir() {
                if dir == root || path.parent().is_some_and(|p| p.parent() == Some(root)) {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|x| x == "json" || x == "arb") {
                entries.push(stamp(path, e.metadata().ok().as_ref()));
            }
        }
    }
    entries.sort();
    // A library in the project folder can be listed twice.
    entries.dedup();
    entries
}

/// What the token picker needs to show a color in any format: the authored
/// CSS, the same color in each format the picker offers, Display P3
/// components for an accurate swatch, and whether it fits in sRGB.
/// Adds one object's fields to another's.
fn merge_into(to: &mut Json, from: Json) {
    if let (Json::Object(to), Json::Object(from)) = (to, from) {
        to.extend(from);
    }
}

/// A token as `tokens` lists it.
fn token_row(project: &Project, t: &TokenSet, path: &str) -> Json {
    let kind = t.kind_of(path).ok().flatten();
    let color = match kind.as_deref() {
        Some("color") => t.space_color(path).ok(),
        _ => None,
    };
    let value = match kind.as_deref() {
        Some("color") => color.map(|c| json!(c.to_color().to_hex())),
        Some("dimension") => t.dimension(path).ok().map(|v| json!(v)),
        Some("file") => t.image(path).ok().map(|(file, _)| json!(file)),
        _ => None,
    };
    let mut row = json!({ "path": path, "type": kind, "value": value,
        "fields": t.fields_for(path) });
    if let (Some("file"), Ok((_, Some(label)))) = (kind.as_deref(), t.image(path)) {
        row["label"] = json!(label);
    }
    if let Some(scopes) = t.get(path).and_then(|t| t.scopes.as_ref()) {
        row["scopes"] = json!(scopes);
    }
    if let Some(how) = t.inferred(path) {
        row["inferred"] = json!(how);
    }
    if t.get(path).is_some_and(|t| project.is_in_library(&t.file)) {
        row["library"] = json!(true);
    }
    if let Some(c) = &color {
        row["color"] = color_info(c);
    }
    let changed = project.modes.changed_by(path);
    if !changed.is_empty() {
        row["modes"] = json!(changed);
    }
    row
}

fn color_info(c: &screens_core::SpaceColor) -> Json {
    use screens_core::ColorSpace;
    let srgb = c.to_color();
    let p3 = c.convert(ColorSpace::DisplayP3).components;
    json!({
        "css": c.to_css(),
        "space": c.space.id(),
        "inSrgb": c.in_gamut(ColorSpace::Srgb),
        "displayP3": [p3[0], p3[1], p3[2], c.alpha],
        "formats": {
            "hex": srgb.to_hex(),
            "oklch": c.convert(ColorSpace::Oklch).to_css(),
            "displayP3": c.convert(ColorSpace::DisplayP3).to_css(),
            "hsl": screens_core::SpaceColor::from_color(srgb.to_srgb_gamut(), ColorSpace::Hsl).to_css(),
        },
    })
}
