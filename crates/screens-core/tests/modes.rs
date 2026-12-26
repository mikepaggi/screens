//! Token collections and modes: reading the DTCG resolver file, resolving,
//! inheriting, checking and setting.

use screens_core::color::Color;
use screens_core::edit::{self, set_mode};
use screens_core::model::Modes;
use screens_core::project::Project;
use screens_core::resolve::{
    EstimateMeasurer, ResolvedNode, ResolvedScreen, resolve_screen_at, resolve_screen_in,
};
use screens_core::validate::{validate_project, validate_screen};
use screens_core::{Diagnostic, Severity};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn write(root: &Path, path: &str, doc: Value) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, doc.to_string()).unwrap();
}

fn px(v: f64) -> Value {
    json!({ "$value": { "value": v, "unit": "px" } })
}

fn base_tokens() -> Value {
    json!({
        "color": {
            "$type": "color",
            "white": { "$value": "#ffffff" },
            "black": { "$value": "#000000" },
            "page": { "$value": "{color.white}" },
            "ink": { "$value": "{color.black}", "$description": "Text" },
            "link": { "$value": "{color.ink}" }
        },
        "space": { "$type": "dimension", "gap": px(16.0), "pad": px(20.0) },
        "breakpoint": { "$type": "dimension", "md": px(768.0), "lg": px(1024.0) }
    })
}

/// Color mode (light, dark), density (comfortable, compact) and the
/// breakpoint collection.
fn resolver() -> Value {
    json!({
        "version": "2025.10",
        "sets": { "base": { "sources": [{ "$ref": "base.tokens.json" }] } },
        "modifiers": {
            "color-mode": {
                "description": "Light or dark",
                "contexts": { "light": [], "dark": [{ "$ref": "color-mode/dark.tokens.json" }] },
                "default": "light"
            },
            "density": {
                "contexts": {
                    "comfortable": [],
                    "compact": [{ "space": { "gap": { "$value": { "value": 4, "unit": "px" } } } }]
                },
                "default": "comfortable"
            },
            "breakpoint": {
                "contexts": {
                    "base": [],
                    "lg": [{ "space": { "pad": { "$value": { "value": 40, "unit": "px" } } } }]
                },
                "default": "base"
            }
        },
        "resolutionOrder": [
            { "$ref": "#/sets/base" },
            { "$ref": "#/modifiers/color-mode" },
            { "$ref": "#/modifiers/density" },
            { "$ref": "#/modifiers/breakpoint" }
        ]
    })
}

fn dark() -> Value {
    json!({ "color": {
        "page": { "$value": "{color.black}" },
        "ink": { "$value": "{color.white}" }
    } })
}

fn text(id: &str) -> Value {
    json!({ "id": id, "type": "text", "text": "Hello", "a11y": { "role": "heading", "level": 1 },
        "style": { "color": "{color.link}", "fontSize": 16 } })
}

fn stack(id: &str, children: Value) -> Value {
    json!({ "id": id, "type": "frame", "x": 0, "y": 0, "fill": "{color.page}",
        "layout": { "direction": "column", "gap": "{space.gap}", "padding": "{space.pad}" },
        "children": children })
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new(children: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write(
            &root,
            "screens.json",
            json!({ "format": "screens/0", "name": "T" }),
        );
        write(&root, "tokens/base.tokens.json", base_tokens());
        write(&root, "tokens/color-mode/dark.tokens.json", dark());
        write(&root, "tokens/app.resolver.json", resolver());
        let f = Fixture { _dir: dir, root };
        f.screen(|s| s["children"] = children);
        f
    }

    fn screen(&self, edit: impl FnOnce(&mut Value)) {
        let path = self.root.join("screens/s.json");
        let mut doc = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap(),
            Err(_) => json!({ "format": "screens/0", "id": "s", "name": "S",
                "width": 400, "height": 800, "fill": "{color.page}" }),
        };
        edit(&mut doc);
        write(&self.root, "screens/s.json", doc);
    }

    fn resolver(&self, edit: impl FnOnce(&mut Value)) {
        let mut doc = resolver();
        edit(&mut doc);
        write(&self.root, "tokens/app.resolver.json", doc);
    }

    fn open(&self) -> Project {
        Project::open(&self.root).unwrap()
    }
}

fn modes(pairs: &[(&str, &str)]) -> Modes {
    let own = |(c, m): &(&str, &str)| (c.to_string(), m.to_string());
    pairs.iter().map(own).collect()
}

fn at(p: &Project, bp: Option<&str>, preview: &[(&str, &str)]) -> ResolvedScreen {
    resolve_screen_in(p, "s", bp, &modes(preview), &EstimateMeasurer)
        .unwrap()
        .0
}

fn node<'a>(s: &'a ResolvedScreen, id: &str) -> &'a ResolvedNode {
    let all = s.walk();
    all.iter().find(|(n, _)| n.id == id).expect(id).0
}

fn ink(s: &ResolvedScreen, id: &str) -> Color {
    node(s, id).text.as_ref().unwrap().color
}

fn codes(diags: &[Diagnostic]) -> Vec<&str> {
    diags.iter().map(|d| d.code.as_str()).collect()
}

// MARK: Reading and resolving

#[test]
fn a_project_without_a_resolver_has_no_collections() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    std::fs::remove_file(f.root.join("tokens/app.resolver.json")).unwrap();
    let p = f.open();
    assert!(p.modes.collections.is_empty() && p.modes.file.is_none());
    // Files in folders below `tokens` are not read, as before.
    assert_eq!(p.tokens.color("color.page").unwrap(), Color::WHITE);
    let s = at(&p, None, &[("color-mode", "dark")]);
    assert_eq!(s.background, Color::WHITE);
    let json = serde_json::to_string(&s).unwrap();
    assert!(
        !json.contains("modes") && !json.contains("ownModes"),
        "{json}"
    );
    assert!(validate_project(&p).iter().all(|d| d.modes.is_empty()));
}

#[test]
fn collections_are_read_in_order_with_their_defaults() {
    let p = Fixture::new(json!([])).open();
    assert_eq!(validate_project(&p), []);
    assert_eq!(p.modes.file.as_deref(), Some("tokens/app.resolver.json"));
    let got: Vec<_> = p
        .modes
        .collections
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.modes.join(","),
                c.default.as_str(),
                c.by_width,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("color-mode", "light,dark".into(), "light", false),
            (
                "density",
                "comfortable,compact".into(),
                "comfortable",
                false
            ),
            ("breakpoint", "base,lg".into(), "base", true),
        ]
    );
    assert_eq!(
        p.modes.collections[0].description.as_deref(),
        Some("Light or dark")
    );
    assert_eq!(
        p.modes
            .changed_by("space.gap")
            .into_iter()
            .collect::<Vec<_>>(),
        [("density", vec!["compact"])]
    );
}

#[test]
fn aliases_follow_the_mode_and_colors_and_layout_both_change() {
    let f = Fixture::new(json!([stack("a", json!([text("t"), text("u")]))]));
    let p = f.open();
    let light = at(&p, None, &[]);
    assert_eq!(
        (light.background, ink(&light, "t")),
        (Color::WHITE, Color::BLACK)
    );
    let dark = at(&p, None, &[("color-mode", "dark")]);
    // `link` is an alias the dark file does not mention.
    assert_eq!(
        (dark.background, ink(&dark, "t")),
        (Color::BLACK, Color::WHITE)
    );
    let apart = |s: &ResolvedScreen| node(s, "u").rect.y - node(s, "t").rect.y;
    let compact = at(&p, None, &[("density", "compact")]);
    assert_eq!(apart(&light) - apart(&compact), 12.0);
    assert_eq!(compact.modes["density"], "compact");
    assert_eq!(compact.modes["color-mode"], "light");
    // The type and description come from the token underneath.
    let tokens = p.tokens_in(&modes(&[("color-mode", "dark")]));
    let t = tokens.get("color.ink").unwrap();
    assert_eq!(t.kind.as_deref(), Some("color"));
    assert_eq!(t.description.as_deref(), Some("Text"));
}

#[test]
fn the_later_collection_wins_a_token_both_change() {
    let f = Fixture::new(json!([]));
    let both = |r: &mut Value| {
        r["modifiers"]["color-mode"]["contexts"]["dark"] = json!([{ "space": { "gap": px(1.0) } }]);
    };
    let on = modes(&[("color-mode", "dark"), ("density", "compact")]);
    f.resolver(both);
    assert_eq!(f.open().tokens_in(&on).dimension("space.gap"), Ok(4.0));
    f.resolver(|r| {
        both(r);
        r["resolutionOrder"].as_array_mut().unwrap().swap(1, 2);
    });
    assert_eq!(f.open().tokens_in(&on).dimension("space.gap"), Ok(1.0));
}

#[test]
fn sources_can_be_sets_pointers_and_inline_and_entries_inline() {
    let f = Fixture::new(json!([]));
    write(
        &f.root,
        "shared/more.json",
        json!({ "parts": { "x": { "$type": "number", "$value": 3 }, "y": { "$type": "number", "$value": 4 } } }),
    );
    f.resolver(|r| {
        r["sets"]["all"] = json!({ "sources": [
            { "$ref": "#/sets/base" },
            { "$ref": "../shared/more.json#/parts", "y": { "$type": "number", "$value": 5 } },
            { "z": { "$type": "number", "$value": 6 } }
        ] });
        r["resolutionOrder"] = json!([
            { "$ref": "#/sets/all" },
            { "name": "brand", "type": "modifier", "default": "a",
              "contexts": { "a": [], "b": [{ "z": { "$value": 7 } }] } }
        ]);
        r.as_object_mut().unwrap().remove("modifiers");
    });
    let p = f.open();
    assert_eq!(validate_project(&p), []);
    let n = |path: &str| p.tokens.number(path).unwrap();
    assert_eq!((n("x"), n("y"), n("z")), (3.0, 5.0, 6.0));
    assert_eq!(p.tokens_in(&modes(&[("brand", "b")])).number("z"), Ok(7.0));
    assert_eq!(
        p.modes.sources,
        ["shared/more.json", "tokens/base.tokens.json"]
    );
}

#[test]
fn broken_resolvers_say_why_and_fall_back_to_the_token_files() {
    type Break = fn(&mut Value);
    let cases: [(&str, Break); 10] = [
        ("`version` must be", |r| r["version"] = json!("1")),
        ("`resolutionOrder` must be a list", |r| {
            r["resolutionOrder"] = json!(3)
        }),
        ("needs a `default`", |r| {
            r["modifiers"]["density"]
                .as_object_mut()
                .unwrap()
                .remove("default");
        }),
        ("default `huge` is not one", |r| {
            r["modifiers"]["density"]["default"] = json!("huge")
        }),
        ("at least one mode", |r| {
            r["modifiers"]["density"]["contexts"] = json!({})
        }),
        ("`#/sets/nope` does not exist", |r| {
            r["resolutionOrder"][0] = json!({ "$ref": "#/sets/nope" })
        }),
        ("is listed twice", |r| {
            r["resolutionOrder"][3] = json!({ "$ref": "#/sets/base" })
        }),
        ("is remote", |r| {
            r["sets"]["base"]["sources"][0] = json!({ "$ref": "https://example.com/t.json" })
        }),
        ("refers back to itself", |r| {
            r["sets"]["base"]["sources"] = json!([{ "$ref": "#/sets/other" }]);
            r["sets"]["other"] = json!({ "sources": [{ "$ref": "#/sets/base" }] });
        }),
        ("must not refer to a modifier", |r| {
            r["sets"]["base"]["sources"] = json!([{ "$ref": "#/modifiers/density" }])
        }),
    ];
    for (message, break_it) in cases {
        let f = Fixture::new(json!([]));
        f.resolver(break_it);
        let p = f.open();
        let d = &p.load_diagnostics;
        assert_eq!(codes(d), ["resolver"], "{message}: {d:?}");
        assert!(d[0].message.contains(message), "{}", d[0].message);
        assert_eq!(d[0].file.as_deref(), Some("tokens/app.resolver.json"));
        assert_eq!(p.tokens.color("color.page"), Ok(Color::WHITE));
        assert!(p.modes.collections.is_empty());
    }
}

#[test]
fn the_resolver_decides_which_files_load() {
    let f = Fixture::new(json!([]));
    write(
        &f.root,
        "tokens/extra.tokens.json",
        json!({ "n": { "$value": 1 } }),
    );
    let d = f.open().load_diagnostics;
    assert_eq!(codes(&d), ["token-unlisted"]);
    assert_eq!(d[0].file.as_deref(), Some("tokens/extra.tokens.json"));
    // Named in the manifest, it has to be on its own there.
    write(
        &f.root,
        "screens.json",
        json!({ "format": "screens/0", "name": "T", "tokens": ["tokens/base.tokens.json"] }),
    );
    assert!(
        f.open().modes.collections.is_empty(),
        "the manifest lists only token files"
    );
    write(
        &f.root,
        "screens.json",
        json!({ "format": "screens/0", "name": "T",
            "tokens": ["tokens/base.tokens.json", "tokens/app.resolver.json"] }),
    );
    let p = f.open();
    assert_eq!(p.modes.collections.len(), 3);
    assert_eq!(codes(&p.load_diagnostics), ["resolver", "token-unlisted"]);
}

// MARK: Setting and inheriting

#[test]
fn the_nearest_mode_wins_one_collection_at_a_time() {
    let mut inner = stack("inner", json!([text("deep"), text("deeper")]));
    inner["modes"] = json!({ "density": "compact" });
    let mut outer = stack("outer", json!([text("near"), inner]));
    outer["modes"] = json!({ "color-mode": "dark" });
    let f = Fixture::new(json!([outer, text("beside")]));
    let p = f.open();
    let s = at(&p, None, &[]);
    assert_eq!(ink(&s, "beside"), Color::BLACK);
    // The frame's own fill is in its mode too.
    assert_eq!(node(&s, "outer").fill, Some(Color::BLACK));
    assert_eq!(ink(&s, "near"), Color::WHITE);
    assert_eq!(ink(&s, "deep"), Color::WHITE, "dark and compact");
    let gap = node(&s, "deeper").rect.y - node(&s, "deep").rect.y - node(&s, "deep").rect.h;
    assert_eq!(gap, 4.0);

    // The screen's mode reaches what nothing nearer sets.
    f.screen(|s| s["modes"] = json!({ "density": "compact", "color-mode": "dark" }));
    f.screen(|s| s["children"][0]["modes"] = json!({ "color-mode": "light" }));
    let s = at(&f.open(), None, &[]);
    assert_eq!(
        (s.background, ink(&s, "beside")),
        (Color::BLACK, Color::WHITE)
    );
    assert_eq!(ink(&s, "near"), Color::BLACK);
    assert_eq!(
        s.own_modes,
        modes(&[("color-mode", "dark"), ("density", "compact")])
    );
}

#[test]
fn a_preview_replaces_the_screens_modes_but_not_a_frames() {
    let mut pinned = stack("pinned", json!([text("in")]));
    pinned["modes"] = json!({ "color-mode": "dark" });
    let f = Fixture::new(json!([pinned, text("out")]));
    f.screen(|s| s["modes"] = json!({ "color-mode": "dark" }));
    let p = f.open();
    let s = at(&p, None, &[("color-mode", "light")]);
    assert_eq!(
        (ink(&s, "out"), ink(&s, "in")),
        (Color::BLACK, Color::WHITE)
    );
    // What the design system does not have changes nothing.
    let s = at(&p, None, &[("color-mode", "sepia"), ("brand", "b")]);
    assert_eq!(s.modes["color-mode"], "dark");
    assert!(!s.modes.contains_key("brand"));
}

#[test]
fn components_take_modes_from_where_they_are_and_can_set_their_own() {
    let instance = |id: &str, more: Value| {
        let mut n = json!({ "id": id, "type": "instance", "component": "card", "x": 0, "y": 0 });
        n.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        n
    };
    let mut dark_frame = stack("frame", json!([instance("in-dark", json!({}))]));
    dark_frame["modes"] = json!({ "color-mode": "dark" });
    let f = Fixture::new(json!([
        dark_frame,
        instance("plain", json!({})),
        instance("by-prop", json!({ "props": { "theme": "dark" } })),
        instance(
            "own",
            json!({ "modes": { "density": "comfortable", "color-mode": "dark" } })
        ),
        instance("by-variant", json!({ "props": { "kind": "promo" } }))
    ]));
    let mut root = stack("card", json!([text("label"), text("more")]));
    root["modes"] = json!({ "density": "compact" });
    root["children"][0] = stack("body", json!([text("label")]));
    root["children"][0]["modes"] = json!({ "color-mode": "{props.theme}" });
    write(
        &f.root,
        "components/card.json",
        json!({ "format": "screens/0", "id": "card", "name": "Card",
            "props": {
                "theme": { "type": "enum", "options": ["light", "dark"], "default": "light" },
                "kind": { "type": "enum", "options": ["normal", "promo"], "default": "normal" }
            },
            "variants": { "kind": { "promo": { "card": { "modes": { "color-mode": "dark" } } } } },
            "root": root }),
    );
    let p = f.open();
    let found = validate_project(&p);
    assert!(
        !found.iter().any(|d| d.code.starts_with("unknown")),
        "{found:#?}"
    );
    let s = at(&p, None, &[]);
    let more = |id: &str| ink(&s, &format!("{id}/more"));
    let label = |id: &str| ink(&s, &format!("{id}/label"));
    assert_eq!(
        (more("plain"), more("in-dark")),
        (Color::BLACK, Color::WHITE)
    );
    assert_eq!(more("by-variant"), Color::WHITE);
    assert_eq!(
        (label("plain"), label("by-prop")),
        (Color::BLACK, Color::WHITE)
    );
    // A frame in the component that sets a mode keeps it, wherever it is.
    assert_eq!(label("in-dark"), Color::BLACK);
    let gap = |id: &str| {
        let (a, b) = (
            node(&s, &format!("{id}/body")).rect,
            node(&s, &format!("{id}/more")).rect,
        );
        b.y - a.y - a.h
    };
    assert_eq!((gap("plain"), gap("own")), (4.0, 16.0));
    assert_eq!(more("own"), Color::WHITE);
    assert_eq!(
        node(&s, "own").modes,
        modes(&[("color-mode", "dark"), ("density", "comfortable")])
    );
}

#[test]
fn modes_change_from_a_breakpoint_up() {
    let f = Fixture::new(json!([stack("a", json!([text("t"), text("u")]))]));
    f.screen(|s| {
        s["modes"] = json!({ "color-mode": "dark" });
        s["breakpoints"] = json!({
            "md": { "modes": { "color-mode": null, "density": "compact" },
                    "overrides": { "a": { "modes": { "color-mode": "dark" } } } },
            "lg": { "overrides": { "a": { "modes": { "color-mode": null } } } }
        });
    });
    let p = f.open();
    assert_eq!(
        validate_screen(&p, "s")
            .iter()
            .filter(|d| d.code.contains("mode"))
            .count(),
        0
    );
    let (base, md, lg) = (
        at(&p, None, &[]),
        at(&p, Some("md"), &[]),
        at(&p, Some("lg"), &[]),
    );
    assert_eq!(base.background, Color::BLACK);
    assert_eq!((md.background, ink(&md, "t")), (Color::WHITE, Color::WHITE));
    assert_eq!(md.modes["density"], "compact");
    // `lg` starts from `md`.
    assert_eq!((lg.background, ink(&lg, "t")), (Color::WHITE, Color::BLACK));
    assert_eq!(lg.modes["density"], "compact");
}

#[test]
fn the_breakpoint_collection_follows_the_width() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    f.screen(|s| s["breakpoints"] = json!({ "md": {}, "lg": {} }));
    let p = f.open();
    let pad = |s: ResolvedScreen| node(&s, "t").rect.y;
    assert_eq!(pad(at(&p, None, &[])), 20.0);
    assert_eq!(pad(at(&p, Some("md"), &[])), 20.0);
    assert_eq!(pad(at(&p, Some("lg"), &[])), 40.0);
    // It is the width that counts, as in a media query.
    assert_eq!(pad(at(&p, Some("lg"), &[("breakpoint", "base")])), 40.0);
    f.screen(|s| s["width"] = json!(1440));
    assert_eq!(pad(at(&f.open(), None, &[])), 40.0);
    // Setting it by hand is refused.
    f.screen(|s| s["modes"] = json!({ "breakpoint": "lg" }));
    let d = validate_screen(&f.open(), "s");
    assert!(
        d.iter()
            .any(|d| d.code == "bad-value" && d.message.contains("width")),
        "{d:?}"
    );
}

#[test]
fn setting_a_mode_is_a_small_edit_that_clears_cleanly() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    let mut p = f.open();
    let before = serde_json::to_string(&p.screens["s"].doc).unwrap();
    // Names match whatever their case, and are stored as the system has them.
    set_mode(&mut p, "s", None, "Color-Mode", Some("DARK"), None).unwrap();
    set_mode(&mut p, "s", Some("a"), "density", Some("compact"), None).unwrap();
    set_mode(&mut p, "s", None, "density", Some("compact"), Some("md")).unwrap();
    set_mode(
        &mut p,
        "s",
        Some("a"),
        "color-mode",
        Some("light"),
        Some("md"),
    )
    .unwrap();
    let doc = serde_json::to_value(&f.open().screens["s"].doc).unwrap();
    assert_eq!(doc["modes"], json!({ "color-mode": "dark" }));
    assert_eq!(doc["children"][0]["modes"], json!({ "density": "compact" }));
    assert_eq!(
        doc["breakpoints"]["md"],
        json!({ "modes": { "density": "compact" },
            "overrides": { "a": { "modes": { "color-mode": "light" } } } })
    );
    for (node, collection, bp) in [
        (None, "color-mode", None),
        (Some("a"), "density", None),
        (None, "density", Some("md")),
        (Some("a"), "color-mode", Some("md")),
    ] {
        set_mode(&mut p, "s", node, collection, None, bp).unwrap();
    }
    edit::remove_breakpoint(&mut p, "s", "md").unwrap();
    assert_eq!(serde_json::to_string(&p.screens["s"].doc).unwrap(), before);

    let mut refused = |node, collection, mode| {
        let e = set_mode(&mut p, "s", node, collection, Some(mode), None);
        e.unwrap_err().to_string()
    };
    assert!(refused(None, "color-mode", "sepia").contains("it has light, dark"));
    assert!(refused(None, "brand", "a").contains("has color-mode, density"));
    assert!(refused(None, "breakpoint", "lg").contains("width"));
    assert!(refused(Some("t"), "color-mode", "dark").contains("put `t` in a frame"));
    assert!(refused(Some("a/b"), "color-mode", "dark").contains("inside a component"));
}

#[test]
fn a_new_token_goes_into_a_set_for_every_mode() {
    let f = Fixture::new(json!([]));
    let mut p = f.open();
    let dark = modes(&[("color-mode", "dark")]);
    p.tokens_in(&dark);
    let copy = p.detached();
    let file = edit::add_token(&mut p, "color.brand", "color", json!("#ff0000")).unwrap();
    assert!(file.ends_with("tokens/base.tokens.json"), "{file:?}");
    for p in [&p, &f.open()] {
        assert!(p.tokens.color("color.brand").is_ok());
        assert!(p.tokens_in(&dark).color("color.brand").is_ok());
    }
    assert!(copy.tokens_in(&dark).color("color.brand").is_err());
}

// MARK: Checking

#[test]
fn a_contrast_failure_in_one_mode_names_it() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    // White text on white, only in dark mode.
    write(
        &f.root,
        "tokens/color-mode/dark.tokens.json",
        json!({ "color": { "ink": { "$value": "{color.white}" } } }),
    );
    let p = f.open();
    let d = validate_screen(&p, "s");
    assert_eq!(codes(&d), ["a11y-contrast"], "{d:#?}");
    assert_eq!(d[0].modes, modes(&[("color-mode", "dark")]));
    assert!(
        d[0].to_string().contains("#t (color-mode: dark):"),
        "{}",
        d[0]
    );
    let json = serde_json::to_value(&d[0]).unwrap();
    assert_eq!(json["modes"], json!({ "color-mode": "dark" }));

    // A screen that is always dark has it as it is set, still with the name.
    f.screen(|s| s["modes"] = json!({ "color-mode": "dark" }));
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["a11y-contrast"]);
    assert_eq!(d[0].modes, modes(&[("color-mode", "dark")]));
    // One that is always light is never shown like that.
    f.screen(|s| s["modes"] = json!({ "color-mode": "light" }));
    assert_eq!(validate_screen(&f.open(), "s"), []);
    // A dark frame has it in the dark.
    f.screen(|s| s["children"][0]["modes"] = json!({ "color-mode": "dark" }));
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["a11y-contrast"]);
    assert_eq!(d[0].modes, modes(&[("color-mode", "dark")]));
}

#[test]
fn a_failure_only_in_the_default_mode_names_that_and_one_in_all_names_none() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    let mut tokens = base_tokens();
    tokens["color"]["ink"]["$value"] = json!("{color.white}");
    write(&f.root, "tokens/base.tokens.json", tokens);
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["a11y-contrast"]);
    assert_eq!(d[0].modes, modes(&[("color-mode", "light")]));

    write(&f.root, "tokens/color-mode/dark.tokens.json", json!({}));
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["a11y-contrast"]);
    assert!(d[0].modes.is_empty());
}

#[test]
fn a_failure_at_a_breakpoint_and_in_a_mode_names_both() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    f.screen(|s| {
        s["breakpoints"] = json!({ "md": { "overrides": { "a": { "fill": "{color.white}" } } } })
    });
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["a11y-contrast"], "{d:#?}");
    assert_eq!(d[0].breakpoint.as_deref(), Some("md"));
    assert_eq!(d[0].modes, modes(&[("color-mode", "dark")]));
    assert!(d[0].to_string().contains("#t @md (color-mode: dark):"));
}

#[test]
fn unknown_collections_and_modes_are_reported_where_they_are_set() {
    let mut a = stack("a", json!([text("t")]));
    a["modes"] = json!({ "brand": "x", "color-mode": "sepia" });
    let f = Fixture::new(json!([a, { "id": "r", "type": "rect", "x": 0, "y": 300,
        "width": 9, "height": 9, "modes": { "color-mode": "dark" } }]));
    f.screen(|s| {
        s["modes"] = json!({ "density": "tiny" });
        s["breakpoints"] = json!({ "md": { "modes": { "theme": "x" } } });
    });
    let d = validate_screen(&f.open(), "s");
    let got: Vec<_> = d
        .iter()
        .map(|d| (d.code.as_str(), d.node.as_deref(), d.breakpoint.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("unknown-collection", Some("a"), None),
            ("unknown-mode", Some("a"), None),
            ("bad-field", Some("r"), None),
            ("unknown-mode", None, None),
            ("unknown-collection", None, Some("md")),
        ],
        "{d:#?}"
    );
}

#[test]
fn a_value_for_each_mode_in_one_token_warns_once_for_a_file() {
    let f = Fixture::new(json!([]));
    let mut base = base_tokens();
    for name in ["a", "b"] {
        base["brand"][name] = json!({ "$value": { "light": "#ffffff", "dark": "#000000" } });
    }
    write(&f.root, "tokens/base.tokens.json", base);
    let mut mode = dark();
    mode["color"]["page"] = json!({ "$value": { "day": "#ffffff", "night": "#000000" } });
    write(&f.root, "tokens/color-mode/dark.tokens.json", mode);
    let found: Vec<_> = validate_project(&f.open())
        .into_iter()
        .filter(|d| d.code == "token-value")
        .collect();
    let files: Vec<_> = found.iter().map(|d| d.file.as_deref().unwrap()).collect();
    assert_eq!(
        files,
        [
            "tokens/base.tokens.json",
            "tokens/color-mode/dark.tokens.json"
        ]
    );
    assert!(found.iter().all(|d| d.severity == Severity::Warning));
    assert!(
        found[0]
            .message
            .contains("2 tokens, such as `brand.a` (light, dark)"),
        "{}",
        found[0]
    );
}

#[test]
fn token_problems_name_their_mode() {
    let f = Fixture::new(json!([]));
    write(
        &f.root,
        "tokens/color-mode/dark.tokens.json",
        json!({
            "color": {
                "ink": { "$value": "{color.link}" },
                "page": { "$value": "{color.gone}" },
                "glow": { "$type": "color", "$value": "#ffffff" }
            },
            "space": { "gap": { "$type": "number", "$value": 3 } },
            "breakpoint": { "md": { "$value": { "value": 700, "unit": "px" } } }
        }),
    );
    let d = validate_project(&f.open());
    let find = |code: &str, part: &str| {
        let found = d
            .iter()
            .find(|d| d.code == code && d.message.contains(part));
        found.unwrap_or_else(|| panic!("no {code} {part} in {d:#?}"))
    };
    let dark = modes(&[("color-mode", "dark")]);
    assert_eq!(find("token", "`color.ink` refers to itself").modes, dark);
    assert_eq!(find("token", "`color.link` refers to itself").modes, dark);
    assert_eq!(find("token", "refers to `color.gone`").modes, dark);
    assert_eq!(find("mode-type", "`space.gap`").modes, dark);
    assert_eq!(find("mode-breakpoint", "`breakpoint.md`").modes, dark);
    let missing = find("mode-missing", "`color.glow`");
    assert_eq!(missing.severity, Severity::Warning);
    assert!(
        missing.message.contains("mode light"),
        "{}",
        missing.message
    );
    assert_eq!(
        missing.file.as_deref(),
        Some("tokens/color-mode/dark.tokens.json")
    );
    // And the screen's fill, which uses `color.page`.
    assert_eq!(d.len(), 7, "{d:#?}");

    // Using a token where its mode has no value is an error there.
    f.screen(|s| s["fill"] = json!("{color.glow}"));
    let d = validate_screen(&f.open(), "s");
    let d: Vec<_> = d.iter().filter(|d| d.code == "token").collect();
    assert_eq!(d.len(), 1, "{d:#?}");
    assert_eq!(d[0].modes, modes(&[("color-mode", "light")]));
}

/// Modes are checked one collection at a time: their sum, not their product.
#[test]
fn checks_grow_with_the_number_of_modes_not_their_combinations() {
    use screens_core::resolve::{ResolvedText, TextMeasurer};
    use screens_core::validate::validate_screen_with;
    use std::cell::Cell;
    struct Counting(Cell<usize>);
    impl TextMeasurer for Counting {
        fn measure(&self, t: &ResolvedText, w: Option<f64>) -> (f64, f64) {
            self.0.set(self.0.get() + 1);
            EstimateMeasurer.measure(t, w)
        }
    }
    let count = |p: &Project| {
        let m = Counting(Cell::new(0));
        validate_screen_with(p, "s", &m);
        m.0.get()
    };
    let f = Fixture::new(json!([text("t")]));
    f.resolver(|r| r["resolutionOrder"] = json!([{ "$ref": "#/sets/base" }]));
    let once = count(&f.open());
    f.resolver(|r| {
        let contexts = json!({ "1": [], "2": [], "3": [], "4": [] });
        for name in ["a", "b", "c"] {
            r["modifiers"][name] = json!({ "contexts": contexts, "default": "1" });
            let entry = json!({ "$ref": format!("#/modifiers/{name}") });
            r["resolutionOrder"].as_array_mut().unwrap().push(entry);
        }
        r["resolutionOrder"].as_array_mut().unwrap().drain(1..4);
    });
    assert_eq!(count(&f.open()), once * 10);
}

#[test]
fn resolving_without_a_preview_is_the_design_as_set() {
    let f = Fixture::new(json!([stack("a", json!([text("t")]))]));
    f.screen(|s| s["modes"] = json!({ "color-mode": "dark" }));
    let p = f.open();
    let (a, _) = resolve_screen_at(&p, "s", None, &EstimateMeasurer).unwrap();
    assert_eq!(a.background, Color::BLACK);
}

const LABEL: &str = "io.github.mikepaggi.screens.label";

fn image(src: &str) -> Value {
    json!({ "id": "logo", "type": "image", "width": 40, "height": 10, "src": src })
}

/// A logo in light and dark, both files there.
fn logo() -> Fixture {
    let f = Fixture::new(json!([stack(
        "a",
        json!([image("{image.logo}"), text("t")])
    )]));
    let mut base = base_tokens();
    base["image"] = json!({ "$type": "file", "logo": {
        "$value": "assets/light.png", "$extensions": { LABEL: "Harbor" } } });
    write(&f.root, "tokens/base.tokens.json", base);
    write(
        &f.root,
        "tokens/color-mode/dark.tokens.json",
        json!({ "image": { "logo": { "$value": "assets/dark.png", "$extensions": { LABEL: "Ember" } } } }),
    );
    write(&f.root, "assets/light.png", json!(""));
    write(&f.root, "assets/dark.png", json!(""));
    f
}

#[test]
fn an_image_token_gives_each_mode_its_own_file_and_name() {
    let f = logo();
    let shown = |preview: &[(&str, &str)]| {
        let s = at(&f.open(), None, preview);
        let n = node(&s, "logo");
        (n.src.clone().unwrap(), n.a11y.label.clone())
    };
    let light = ("assets/light.png".to_owned(), Some("Harbor".to_owned()));
    let dark = ("assets/dark.png".to_owned(), Some("Ember".to_owned()));
    assert_eq!(shown(&[]), light);
    assert_eq!(shown(&[("color-mode", "dark")]), dark);
    // A frame's mode counts, as for any other token.
    f.screen(|s| s["children"][0]["modes"] = json!({ "color-mode": "dark" }));
    assert_eq!(shown(&[]), dark);
    assert_eq!(validate_project(&f.open()), []);
    // The layer's own name wins.
    f.screen(|s| s["children"][0]["children"][0]["a11y"] = json!({ "label": "Home" }));
    assert_eq!(shown(&[]).1.as_deref(), Some("Home"));
}

#[test]
fn an_image_token_can_point_at_another_and_keeps_its_name() {
    let f = logo();
    f.screen(|s| s["children"][0]["children"][0]["src"] = json!("{image.header}"));
    let mut base = base_tokens();
    base["image"] = json!({ "$type": "file",
        "logo": { "$value": "assets/light.png", "$extensions": { LABEL: "Harbor" } },
        "header": { "$value": "{image.logo}" } });
    write(&f.root, "tokens/base.tokens.json", base);
    let s = at(&f.open(), None, &[("color-mode", "dark")]);
    let n = node(&s, "logo");
    assert_eq!(n.src.as_deref(), Some("assets/dark.png"));
    assert_eq!(n.a11y.label.as_deref(), Some("Ember"));
}

#[test]
fn image_problems_in_one_mode_name_it() {
    let dark = modes(&[("color-mode", "dark")]);
    let f = logo();
    std::fs::remove_file(f.root.join("assets/dark.png")).unwrap();
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["image-missing"], "{d:#?}");
    assert_eq!((d[0].severity, &d[0].modes), (Severity::Warning, &dark));
    assert!(d[0].message.contains("assets/dark.png"), "{}", d[0]);

    // A name does not carry over to a mode's own file.
    write(&f.root, "assets/dark.png", json!(""));
    write(
        &f.root,
        "tokens/color-mode/dark.tokens.json",
        json!({ "image": { "logo": { "$value": "assets/dark.png" } } }),
    );
    let d = validate_screen(&f.open(), "s");
    assert_eq!(codes(&d), ["a11y-image-label"], "{d:#?}");
    assert_eq!(d[0].modes, dark);
}

#[test]
fn an_image_takes_a_path_or_a_file_token_only() {
    let f = logo();
    let src = |v: &str| f.screen(|s| s["children"][0]["children"][0]["src"] = json!(v));
    let label = |v: Value| f.screen(|s| s["children"][0]["children"][0]["a11y"] = v);
    label(json!({ "hidden": true }));
    src("assets/light.png");
    assert_eq!(validate_screen(&f.open(), "s"), []);
    for (token, says) in [
        ("{color.page}", "is a color, expected file"),
        ("{image.nope}", "does not exist"),
    ] {
        src(token);
        let d = validate_screen(&f.open(), "s");
        // The bad token alone, not a missing image as well.
        assert_eq!(codes(&d), ["token"], "{d:#?}");
        assert!(d[0].message.contains(says), "{}", d[0]);
    }
}

fn written(root: &Path) -> Value {
    let text = std::fs::read_to_string(root.join("tokens/color-mode/dark.tokens.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_token_gets_a_value_of_its_own_in_a_mode() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "screens.json",
        json!({ "format": "screens/0", "name": "T" }),
    );
    write(root, "tokens/base.tokens.json", base_tokens());
    write(root, "tokens/t.resolver.json", resolver());
    write(
        root,
        "tokens/color-mode/dark.tokens.json",
        json!({ "color": { "page": { "$type": "color", "$value": "{color.black}", "$description": "Night" } } }),
    );
    let mut p = Project::open(root).unwrap();
    let mut set = |token: &str, collection: &str, mode: &str, value: Value| {
        edit::set_token_mode(&mut p, token, collection, mode, &value).map_err(|e| e.to_string())
    };
    let file = set("color.ink", "color-mode", "dark", json!("#ff0000")).unwrap();
    assert!(file.ends_with("tokens/color-mode/dark.tokens.json"));
    set("color.page", "color-mode", "dark", json!("{color.ink}")).unwrap();
    let doc = written(root);
    // It says its type, as its group doesn't, and what was there stays.
    assert_eq!(doc["color"]["ink"]["$type"], "color");
    assert_eq!(doc["color"]["ink"]["$value"]["hex"], "#ff0000");
    assert_eq!(doc["color"]["page"]["$description"], "Night");
    assert_eq!(doc["color"]["page"]["$value"], "{color.ink}");
    set("space.gap", "color-mode", "dark", json!(12)).unwrap();
    let gap = written(root)["space"]["gap"]["$value"].clone();
    assert_eq!(gap["value"].as_f64(), Some(12.0));
    assert_eq!(gap["unit"], "px");
    // Back to normal, and nothing is left of its group.
    set("space.gap", "color-mode", "dark", Value::Null).unwrap();
    assert_eq!(written(root).get("space"), None);

    let before = written(root);
    for (token, collection, mode, value, why) in [
        (
            "color.ink",
            "color-mode",
            "dim",
            json!("#fff"),
            "no mode `dim`",
        ),
        (
            "color.ink",
            "colour",
            "dark",
            json!("#fff"),
            "does not exist",
        ),
        (
            "color.ink",
            "color-mode",
            "light",
            json!("#fff"),
            "is the default",
        ),
        (
            "color.nope",
            "color-mode",
            "dark",
            json!("#fff"),
            "no token `color.nope`",
        ),
        (
            "color.ink",
            "color-mode",
            "dark",
            json!("reddish"),
            "not a CSS color",
        ),
        (
            "color.ink",
            "color-mode",
            "dark",
            json!(4),
            "a CSS color or",
        ),
        (
            "space.pad",
            "color-mode",
            "dark",
            json!("wide"),
            "a number of points",
        ),
        (
            "space.pad",
            "color-mode",
            "dark",
            Value::Null,
            "no value of its own",
        ),
        // Written inside the resolver file.
        (
            "space.gap",
            "density",
            "compact",
            json!(2),
            "can't be edited here",
        ),
        ("space.pad", "density", "compact", json!(2), "no token file"),
    ] {
        let e = set(token, collection, mode, value).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
        assert_eq!(written(root), before);
    }
    let dark: Modes = modes(&[("color-mode", "dark")]);
    assert_eq!(
        p.tokens_in(&dark).color("color.page").unwrap(),
        Color::parse_hex("#ff0000").unwrap()
    );
    assert_eq!(
        p.tokens.color("color.ink").unwrap(),
        Color::parse_hex("#000000").unwrap()
    );
}

/// A file that two modes use can't change for one of them.
#[test]
fn a_file_that_modes_share_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "screens.json",
        json!({ "format": "screens/0", "name": "T" }),
    );
    write(root, "tokens/base.tokens.json", base_tokens());
    write(
        root,
        "tokens/color-mode/dark.tokens.json",
        json!({ "color": { "page": { "$type": "color", "$value": "{color.black}" } } }),
    );
    let mut shared = resolver();
    shared["modifiers"]["color-mode"]["contexts"]["dim"] =
        json!([{ "$ref": "color-mode/dark.tokens.json" }]);
    write(root, "tokens/t.resolver.json", shared);
    let mut p = Project::open(root).unwrap();
    for (token, why) in [
        ("color.page", "used for something else"),
        ("color.ink", "no token file"),
    ] {
        let e = edit::set_token_mode(&mut p, token, "color-mode", "dark", &json!("#fff"));
        assert!(e.unwrap_err().to_string().contains(why));
    }
}
