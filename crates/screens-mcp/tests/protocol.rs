use screens_mcp::Server;
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn starter() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/starter.screens");
    let dst = tmp.path().join("starter.screens");
    copy_dir(&src, &dst);
    (tmp, dst)
}

fn call(server: &mut Server, name: &str, args: Json) -> Json {
    let reply = server
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }))
        .unwrap();
    reply["result"].clone()
}

#[test]
fn legacy_handshake() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }))
        .unwrap();
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r["result"]["serverInfo"]["name"], "screens");
    assert!(r["result"]["capabilities"]["tools"].is_object());
    // Unknown versions fall back to our newest legacy version.
    let r = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "1999-01-01" } }))
        .unwrap();
    assert_eq!(r["result"]["protocolVersion"], "2025-11-25");
    assert!(
        s.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .is_none()
    );
}

#[test]
fn modern_discover_and_version_check() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let meta = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
    let r = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": { "_meta": meta } }))
        .unwrap();
    assert_eq!(r["result"]["resultType"], "complete");
    assert!(
        r["result"]["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28"))
    );

    // The schema requires caching hints on both, and Codex refuses to connect
    // when they are missing.
    let list = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": { "_meta": meta } }))
        .unwrap();
    for reply in [&r, &list] {
        assert_eq!(reply["result"]["ttlMs"], 0);
        assert_eq!(reply["result"]["cacheScope"], "public");
    }

    let r = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list",
            "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "2030-01-01" } } }))
        .unwrap();
    assert_eq!(r["error"]["code"], -32022);
    assert_eq!(r["error"]["data"]["requested"], "2030-01-01");

    let r = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" }))
        .unwrap();
    assert_eq!(r["error"]["code"], -32601);
}

/// Grok Build's `grok` cuts instructions at about 2,000 characters, and the model
/// never sees the rest.
#[test]
fn instructions_are_short_enough_for_every_client() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .unwrap();
    let length = r["result"]["instructions"].as_str().unwrap().len();
    assert!(length <= 2000, "instructions are {length} bytes");
}

/// GitHub Copilot, which VS Code uses, doesn't show the model a server's
/// instructions by default, so the main rules are in the tools as well.
#[test]
fn the_main_rules_are_in_tool_descriptions() {
    let tools = screens_mcp::tools();
    let description = |name: &str| {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        tool["description"].as_str().unwrap().to_owned()
    };
    assert!(description("screens_project").contains("not by editing the project's files"));
    let read = description("screens_get_screen");
    assert!(read.contains("Before writing code") && read.contains("`behavior`"));
    let add = description("screens_add_node");
    for rule in ["design tokens", "auto layout", "reuse components"] {
        assert!(
            add.contains(rule),
            "screens_add_node doesn't mention {rule}"
        );
    }
}

#[test]
fn every_tool_has_a_schema() {
    for t in screens_mcp::tools() {
        assert!(t["name"].as_str().unwrap().starts_with("screens_"));
        assert_eq!(t["inputSchema"]["type"], "object");
        assert!(!t["description"].as_str().unwrap().is_empty());
    }
}

#[test]
fn project_says_which_repository_it_uses() {
    let (tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let repository = |s: &mut Server| {
        let r = call(s, "screens_project", json!({}));
        r["structuredContent"]["repository"].clone()
    };
    assert_eq!(repository(&mut s), json!(null));
    screens_core::git::local::prepare(&dir).unwrap();
    let found = repository(&mut s);
    assert_eq!(found["local"], true, "{found}");
    assert!(found["root"].as_str().unwrap().ends_with("starter.screens"));
    assert_eq!(found["surrounding"], json!(null));
    assert_eq!(found["synced"], json!(null));
    let dropbox = tmp.path().join(".dropbox.cache");
    std::fs::create_dir(&dropbox).unwrap();
    assert_eq!(repository(&mut s)["synced"], "Dropbox");
    std::fs::remove_dir(&dropbox).unwrap();

    let outer = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(tmp.path())
        .status();
    assert!(outer.unwrap().success());
    let found = repository(&mut s);
    assert_eq!(found["local"], true, "it doesn't switch by itself");
    assert!(found["surrounding"]["root"].is_string(), "{found}");
}

#[test]
fn read_tools() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["isError"], false);
    let r = call(&mut s, "screens_get_screen", json!({ "screen": "home" }));
    assert_eq!(r["structuredContent"]["document"]["id"], "home");
    assert!(r["structuredContent"]["diagnostics"].is_array());
    let r = call(&mut s, "screens_render", json!({ "screen": "home" }));
    assert_eq!(r["content"][0]["type"], "image");
    assert!(r["content"][0]["data"].as_str().unwrap().len() > 1000);
    let r = call(&mut s, "screens_a11y", json!({ "screen": "home" }));
    assert_eq!(r["isError"], false);
    let r = call(&mut s, "screens_get_screen", json!({ "screen": "missing" }));
    assert_eq!(r["isError"], true);
}

/// `screens_inspect_screen` is the longest reply agents read, so it leaves out
/// what other tools return and fields that say nothing.
#[test]
fn inspect_leaves_out_repeats_and_defaults() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home" }),
    );
    let base = &r["structuredContent"];
    let keys: Vec<&String> = base.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["screen", "states", "diagnostics", "area"]);
    // Both forms of the reply are trimmed.
    let text: Json = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, base);

    let page = &base["screen"]["children"][0];
    assert_eq!(
        page["rect"],
        json!({ "x": 0.0, "y": 0.0, "w": 390.0, "h": 844.0 })
    );
    assert_eq!(page["clip"], true, "only the default is left out");
    let logo = &page["children"][0]["children"][0];
    assert_eq!(
        logo,
        &json!({
            "id": "logo",
            "kind": "ellipse",
            "name": "Logo mark",
            "rect": { "x": 24.0, "y": 64.0, "w": 40.0, "h": 40.0 },
            "fill": "#2457f5",
            "a11y": { "hidden": true },
        })
    );
    // Layers inside instances are trimmed too, and text keeps every field.
    let label = &page["children"][1]["children"][0]["children"][0];
    assert_eq!(label["id"], "sign-in/label");
    assert!(label.get("stroke").is_none(), "{label}");
    assert_eq!(label["text"]["wrap"], false);

    // Only here is the document shown with a breakpoint's overrides applied.
    let r = call(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home", "breakpoint": "md" }),
    );
    let md = &r["structuredContent"];
    assert_eq!(md["document"]["children"][0]["width"], 768.0);
    assert_eq!(md["overrides"]["intro"]["width"], 480);
    assert!(md.get("readingOrder").is_none());
}

/// Large screens are too long to read whole, so agents can read a layer or a
/// few levels, and cannot write what they read back over the whole screen.
#[test]
fn screens_can_be_read_in_part() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let mut read = |tool: &str, args: Json| {
        let r = call(&mut s, tool, args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    let inspect = "screens_inspect_screen";
    let whole = read(inspect, json!({ "screen": "home" }));
    let card = &whole["screen"]["children"][0]["children"][0]["children"][1]["children"][2];
    assert_eq!(card["id"], "card");

    // A layer is where it is on the screen, as in the whole reply.
    let r = read(inspect, json!({ "screen": "home", "node": "card" }));
    assert_eq!(r["screen"]["children"], json!([card]));
    assert_eq!(r["screen"]["partial"], true);
    assert_eq!(r["screen"]["width"], 390.0);

    let r = read(inspect, json!({ "screen": "home", "depth": 2 }));
    let intro = &r["screen"]["children"][0]["children"][0];
    assert_eq!(intro["childCount"], 2);
    assert!(intro.get("children").is_none());

    // At a breakpoint the document is cut too. A layer inside an instance is
    // stored in the component, so the document has the instance.
    let r = read(
        inspect,
        json!({ "screen": "home", "node": "sign-in/label", "breakpoint": "md" }),
    );
    assert_eq!(r["screen"]["children"][0]["id"], "sign-in/label");
    assert_eq!(r["document"]["children"][0]["id"], "sign-in");
    assert_eq!(r["breakpoint"]["name"], "md");

    let r = read(
        "screens_get_screen",
        json!({ "screen": "home", "node": "intro", "depth": 0 }),
    );
    let part = r["document"].clone();
    assert_eq!(part["children"][0]["childCount"], 2);
    assert_eq!(
        part["breakpoints"]["md"]["overrides"],
        json!({ "intro": { "width": 480 } })
    );

    let file = dir.join("screens/home.json");
    let before = std::fs::read(&file).unwrap();
    for force in [false, true] {
        let r = call(
            &mut s,
            "screens_write_screen",
            json!({ "document": part, "force": force }),
        );
        assert_eq!(r["isError"], true);
        let said = r["content"][0]["text"].as_str().unwrap();
        assert!(said.contains("only part of the screen"), "{said}");
    }
    // Nor can a layer whose children were left out be added again.
    let layer = part["children"][0].clone();
    let r = call(
        &mut s,
        "screens_add_node",
        json!({ "screen": "settings", "node": layer }),
    );
    assert_eq!(r["isError"], true);
    assert_eq!(std::fs::read(&file).unwrap(), before);

    for bad in [json!({ "node": "nope" }), json!({ "depth": -1 })] {
        let mut args = bad.clone();
        args["screen"] = json!("home");
        for tool in [inspect, "screens_get_screen"] {
            assert_eq!(
                call(&mut s, tool, args.clone())["isError"],
                true,
                "{tool} {bad}"
            );
        }
    }
}

/// Some clients pass on this text and not `structuredContent`, and every space
/// of indentation costs an agent.
#[test]
fn text_replies_are_minified() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    for (tool, args) in [
        ("screens_project", json!({})),
        ("screens_get_screen", json!({ "screen": "home" })),
        ("screens_tokens", json!({})),
    ] {
        let r = call(&mut s, tool, args);
        assert_eq!(
            r["content"][0]["text"],
            r["structuredContent"].to_string(),
            "{tool}"
        );
    }
}

#[test]
fn tokens_for_a_field() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(&mut s, "screens_tokens", json!({ "field": "layout.gap" }));
    assert_eq!(r["isError"], false, "{r}");
    let tokens = r["structuredContent"]["tokens"].as_array().unwrap();
    assert!(!tokens.is_empty());
    assert!(
        tokens
            .iter()
            .all(|t| t["path"].as_str().unwrap().starts_with("space.")),
        "{r}"
    );
    let r = call(&mut s, "screens_tokens", json!({ "field": "x" }));
    assert_eq!(r["isError"], true, "{r}");
}

/// Agents write token references, so a color's other notations are only there
/// when they ask.
#[test]
fn token_replies_are_short_unless_asked() {
    let (_tmp, dir) = starter();
    let file = dir.join("tokens/base.tokens.json");
    let mut doc: Json = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    doc["color"]["vivid"] = json!({ "$value": {
        "colorSpace": "display-p3", "components": [1.0, 0.0, 0.0]
    }});
    std::fs::write(&file, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    let mut s = Server::open(&dir).unwrap();
    let mut tokens = |args: Json| -> Vec<Json> {
        let r = call(&mut s, "screens_tokens", args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"]["tokens"].as_array().unwrap().clone()
    };
    let find = |list: &[Json], path: &str| -> Json {
        list.iter().find(|t| t["path"] == path).unwrap().clone()
    };

    let short = tokens(json!({}));
    assert_eq!(
        find(&short, "color.accent.default"),
        json!({
            "path": "color.accent.default",
            "type": "color",
            "value": "#2457f5",
            "fields": ["fill", "style.color"],
            "modes": { "color-mode": ["dark"] },
        })
    );
    // An empty list says not to use it directly, so it stays.
    assert_eq!(find(&short, "color.neutral.200")["fields"], json!([]));
    // Its hex value is only the nearest one.
    assert_eq!(find(&short, "color.vivid")["inSrgb"], false);

    let full = tokens(json!({ "details": true }));
    assert_eq!(full.len(), short.len());
    let accent = find(&full, "color.accent.default");
    assert_eq!(accent["scopes"], json!(["fill", "text"]));
    assert_eq!(accent["color"]["space"], "oklch");
    assert!(accent["color"]["formats"]["hsl"].is_string());

    let gaps = tokens(json!({ "field": "layout.gap", "details": false }));
    assert!(gaps.iter().all(|t| t.get("scopes").is_none()));
    let r = call(&mut s, "screens_tokens", json!({ "details": "yes" }));
    assert_eq!(r["isError"], true);
}

#[test]
fn export_writes_screenshots_inside_the_project() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(
        &mut s,
        "screens_export",
        json!({ "screens": ["settings"], "breakpoints": false, "a11y": true, "scale": 1 }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let images = r["structuredContent"]["images"].as_array().unwrap();
    assert_eq!(images.len(), 1);
    let shots = dir.join("screenshots");
    assert!(shots.join("settings.png").is_file());
    assert!(shots.join("settings.a11y.png").is_file());
    assert!(shots.join("settings.a11y.md").is_file());
    assert!(shots.join("index.json").is_file());
    // The project still opens and validates with the screenshots in it.
    let r = call(&mut s, "screens_validate", json!({}));
    assert_eq!(r["isError"], false);
    let r = call(&mut s, "screens_export", json!({ "screens": ["missing"] }));
    assert_eq!(r["isError"], true);
}

#[test]
fn export_takes_modes() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let mut export = |args: Json| {
        let mut all = json!({ "screens": ["settings"], "breakpoints": false, "scale": 1 });
        let more = args.as_object().unwrap().clone();
        all.as_object_mut().unwrap().extend(more);
        call(&mut s, "screens_export", all)
    };
    let shown = |r: &Json| -> Vec<(String, Json)> {
        assert_eq!(r["isError"], false, "{r}");
        let images = r["structuredContent"]["images"].as_array().unwrap();
        let one = |i: &Json| (i["image"].as_str().unwrap().to_owned(), i["modes"].clone());
        images.iter().map(one).collect()
    };
    let modes = |color: &str, density: &str| json!({ "color-mode": color, "density": density });
    let r = export(json!({ "modes": { "color-mode": "dark" } }));
    assert_eq!(
        shown(&r),
        [("settings.dark.png".into(), modes("dark", "comfortable"))]
    );
    let r = export(json!({ "allModes": true }));
    assert_eq!(
        shown(&r),
        [
            ("settings.png".into(), modes("light", "comfortable")),
            ("settings.dark.png".into(), modes("dark", "comfortable")),
            ("settings.compact.png".into(), modes("light", "compact")),
        ]
    );
    assert!(dir.join("screenshots/settings.compact.png").is_file());
    for bad in [
        json!({ "theme": "dark" }),
        json!({ "color-mode": "dim" }),
        json!("dark"),
    ] {
        let r = export(json!({ "modes": bad }));
        assert_eq!(r["isError"], true, "{r}");
    }
}

#[test]
fn edits_are_saved_and_bad_edits_rolled_back() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let file = dir.join("screens/home.json");

    let r = call(
        &mut s,
        "screens_set",
        json!({ "screen": "home", "node": "title", "field": "text", "value": "Hello" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("\"Hello\"")
    );

    // Raw colors break strictTokens: rejected and the file is untouched.
    let before = std::fs::read_to_string(&file).unwrap();
    let r = call(
        &mut s,
        "screens_set",
        json!({ "screen": "home", "node": "title", "field": "style.color", "value": "#ff0000" }),
    );
    assert_eq!(r["isError"], true, "{r}");
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("rejected")
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    let r = call(
        &mut s,
        "screens_add_node",
        json!({ "screen": "home", "parent": "actions",
        "node": { "id": "help", "type": "instance", "component": "button", "width": "fill",
                  "props": { "label": "Get help", "variant": "secondary" } } }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let r = call(
        &mut s,
        "screens_remove_node",
        json!({ "screen": "home", "node": "help" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    assert!(!std::fs::read_to_string(&file).unwrap().contains("\"help\""));

    let r = call(
        &mut s,
        "screens_group",
        json!({ "screen": "home", "nodes": ["title"], "id": "title-group" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    // Only frames take auto layout.
    let r = call(
        &mut s,
        "screens_add_auto_layout",
        json!({ "screen": "home", "node": "title" }),
    );
    assert_eq!(r["isError"], true, "{r}");
    let r = call(
        &mut s,
        "screens_add_auto_layout",
        json!({ "screen": "home", "node": "title-group", "direction": "row" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    // Out to the top level and back in again; a layer is not a frame.
    let r = call(
        &mut s,
        "screens_move_into",
        json!({ "screen": "home", "node": "title", "parent": null, "index": 0 }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let r = call(
        &mut s,
        "screens_move_into",
        json!({ "screen": "home", "node": "title-group", "parent": "title" }),
    );
    assert_eq!(r["isError"], true, "{r}");
    let r = call(
        &mut s,
        "screens_move_into",
        json!({ "screen": "home", "node": "title", "parent": "title-group" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let r = call(
        &mut s,
        "screens_reorder_node",
        json!({ "screen": "home", "node": "title-group", "index": 0 }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let r = call(
        &mut s,
        "screens_ungroup",
        json!({ "screen": "home", "node": "title-group" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["children"], json!(["title"]));
    assert!(
        !std::fs::read_to_string(&file)
            .unwrap()
            .contains("title-group")
    );

    // Wrapped in an auto layout stack in one step.
    let r = call(
        &mut s,
        "screens_group",
        json!({ "screen": "home", "nodes": ["title"], "id": "title-stack", "direction": "row" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(
        saved
            .to_string()
            .contains(r#""layout":{"direction":"row"}"#),
        "{saved}"
    );
    let r = call(
        &mut s,
        "screens_group",
        json!({ "screen": "home", "nodes": ["title-stack"], "id": "x", "direction": "diagonal" }),
    );
    assert_eq!(r["isError"], true, "{r}");

    let r = call(&mut s, "screens_nope", json!({}));
    assert_eq!(r["isError"], true);
}

#[test]
fn breakpoint_tools() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(&mut s, "screens_project", json!({}));
    let names: Vec<&str> = r["structuredContent"]["breakpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["md", "lg"]);
    assert_eq!(
        r["structuredContent"]["screens"][0]["breakpoints"][0]["name"],
        "md"
    );

    let r = call(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home", "breakpoint": "md" }),
    );
    assert_eq!(r["structuredContent"]["screen"]["width"], 768.0);
    assert_eq!(r["structuredContent"]["breakpoint"]["name"], "md");

    // An unreadable color at one breakpoint is refused like any other edit.
    let r = call(
        &mut s,
        "screens_set",
        json!({ "screen": "home", "node": "title", "field": "style.color", "value": "{color.surface.subtle}", "breakpoint": "lg" }),
    );
    assert_eq!(r["isError"], true, "{r}");
    let r = call(
        &mut s,
        "screens_set",
        json!({ "screen": "home", "node": "title", "field": "text", "value": "Welcome back to Screens", "breakpoint": "lg" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let r = call(
        &mut s,
        "screens_render",
        json!({ "screen": "home", "breakpoint": "lg" }),
    );
    assert_eq!(r["content"][0]["type"], "image");
    let r = call(
        &mut s,
        "screens_remove_breakpoint",
        json!({ "screen": "home", "name": "lg" }),
    );
    assert_eq!(r["isError"], false);
    let r = call(
        &mut s,
        "screens_add_breakpoint",
        json!({ "screen": "home", "name": "xl" }),
    );
    assert_eq!(r["isError"], true);
}

#[test]
fn a_platform_is_shown_and_then_added() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let manifest = || std::fs::read_to_string(dir.join("screens.json")).unwrap();
    let before = manifest();

    let args = json!({ "platform": "android" });
    let r = call(&mut s, "screens_suggest_platform", args);
    assert_eq!(r["isError"], false, "{r}");
    let plan = &r["structuredContent"];
    let target = json!({ "id": "minTouchTarget", "from": 44.0, "to": 48.0, "included": true,
        "message": "Raise the smallest touch target from 44 to 48 points" });
    assert!(
        plan["changes"].as_array().unwrap().contains(&target),
        "{plan}"
    );
    assert!(plan["problems"][0]["name"].is_string(), "{plan}");
    assert_eq!(manifest(), before);

    let args = json!({ "platform": "android", "changes": ["minTouchTarget"] });
    let r = call(&mut s, "screens_add_platform", args.clone());
    assert_eq!(r["structuredContent"]["applied"], true, "{r}");
    assert_ne!(manifest(), before);
    // It is done, so the change isn't there any more.
    let r = call(&mut s, "screens_add_platform", args);
    assert_eq!(r["isError"], true, "{r}");
}

#[test]
fn a_library_is_checked_attached_and_detached() {
    let (tmp, dir) = starter();
    let system = tmp.path().join("system");
    std::fs::create_dir(&system).unwrap();
    std::fs::rename(dir.join("tokens"), system.join("tokens")).unwrap();
    std::fs::rename(dir.join("components"), system.join("components")).unwrap();
    let mut s = Server::open(&dir).unwrap();
    let manifest = || std::fs::read_to_string(dir.join("screens.json")).unwrap();
    let before = manifest();

    let args = json!({ "path": system });
    let r = call(&mut s, "screens_check_library", args.clone());
    let plan = &r["structuredContent"];
    assert_eq!(
        (&plan["path"], &plan["problems"]),
        (&json!("../system"), &json!([])),
        "{r}"
    );
    assert_eq!(manifest(), before);
    let r = call(&mut s, "screens_attach_library", args);
    assert_eq!(r["isError"], false, "{r}");
    let r = call(&mut s, "screens_validate", json!({}));
    // Only errors: there is a warning where the font isn't installed.
    let found = r["structuredContent"]["diagnostics"].as_array().unwrap();
    assert!(found.iter().all(|d| d["severity"] != "error"), "{r}");

    let r = call(&mut s, "screens_detach_library", json!({}));
    assert_eq!(r["isError"], true, "{r}");
    let r = call(&mut s, "screens_detach_library", json!({ "force": true }));
    assert_eq!(r["isError"], false, "{r}");
    assert!(!manifest().contains("libraries"));
}

#[test]
fn tokens_are_imported_from_a_file_or_a_document() {
    let (tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    // An app with the same project open.
    let mut app = screens_ffi::Session::open(&dir).unwrap();
    app.handle(&json!({ "cmd": "reload_if_changed" }));
    let resolver = || {
        let found = std::fs::read_dir(dir.join("tokens")).unwrap();
        let mut files = found.map(|e| e.unwrap().path());
        let file = files.find(|p| p.to_string_lossy().ends_with(".resolver.json"));
        std::fs::read_to_string(file.unwrap()).unwrap()
    };
    let before = resolver();

    let mut css = String::from(":root { --acme-ink: #111111; --acme-gap: 12px;");
    for i in 0..60 {
        css += &format!("--ease-{i}: cubic-bezier(0, 0, 1, 1);");
    }
    std::fs::write(tmp.path().join("acme.css"), css + "}").unwrap();
    let r = call(
        &mut s,
        "screens_import_tokens",
        json!({ "file": "../acme.css" }),
    );
    let got = &r["structuredContent"];
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(got["file"], "tokens/acme.tokens.json");
    assert_eq!(
        (&got["tokens"], &got["replaced"], &got["used"]),
        (&json!(2), &json!(false), &json!(true))
    );
    assert_eq!(got["skipped"].as_array().unwrap().len(), 50);
    assert_eq!(got["skippedMore"], 10);
    assert_eq!(got["diagnostics"], json!([]));
    assert!(got["listedIn"].is_string(), "{r}");
    let imported = dir.join("tokens/acme.tokens.json");
    assert!(imported.is_file() && resolver() != before);

    // The app undoes it as one step, with the resolver file.
    assert_eq!(
        app.handle(&json!({ "cmd": "reload_if_changed" }))["ok"],
        true
    );
    let r = app.handle(&json!({ "cmd": "undo" }));
    assert_eq!(r["ok"], true, "{r}");
    assert!(!imported.exists());
    assert_eq!(resolver(), before);

    // Dark values join the project's own dark mode, and go with one undo.
    let css = ":root { --acme-ink: #111111 } .dark { --acme-ink: #eeeeee }";
    std::fs::write(tmp.path().join("acme.css"), css).unwrap();
    let args = json!({ "file": "../acme.css" });
    let r = call(&mut s, "screens_import_tokens", args);
    let file = "tokens/color-mode/acme-dark.tokens.json";
    assert_eq!(
        r["structuredContent"]["dark"],
        json!({ "file": file, "tokens": 1, "collection": "color-mode", "mode": "dark", "from": [".dark"] }),
        "{r}"
    );
    assert!(dir.join(file).is_file());
    assert_eq!(
        app.handle(&json!({ "cmd": "reload_if_changed" }))["ok"],
        true
    );
    assert_eq!(app.handle(&json!({ "cmd": "undo" }))["ok"], true);
    assert!(!dir.join(file).exists() && !imported.exists());
    assert_eq!(resolver(), before);

    let ink = json!({ "acme": { "ink": { "$type": "color", "$value": "#111111" } } });
    let args = json!({ "document": ink, "name": "acme" });
    let r = call(&mut s, "screens_import_tokens", args.clone());
    assert_eq!(r["isError"], false, "{r}");
    let r = call(&mut s, "screens_import_tokens", args);
    assert_eq!(r["structuredContent"]["replaced"], true, "{r}");
    assert_eq!(r["structuredContent"]["listedIn"], Json::Null);
    let r = call(&mut s, "screens_tokens", json!({}));
    assert!(r.to_string().contains("acme.ink"));

    // Without a dark theme, the project's own dark values stay, and are named.
    let line =
        json!({ "color": { "border": { "default": { "$type": "color", "$value": "#e0e0e0" } } } });
    for check in [true, false] {
        let args = json!({ "document": line, "name": "line", "check": check });
        let r = call(&mut s, "screens_import_tokens", args);
        let kept = &r["structuredContent"]["keepsDark"];
        assert_eq!(*kept, json!(["color.border.default"]), "{r}");
    }

    // A check writes nothing, and says what would change.
    let before = std::fs::read(&imported).unwrap();
    let inferred =
        json!({ "io.github.mikepaggi.screens.source": { "inferred": "measured in a screenshot" } });
    let ink = json!({ "acme": { "paper": { "$type": "color", "$value": "#eeeeee", "$extensions": inferred } } });
    let mut args = json!({ "document": ink, "name": "acme", "check": true });
    let r = call(&mut s, "screens_import_tokens", args.clone());
    let changes = &r["structuredContent"]["changes"];
    assert_eq!(changes["added"][0]["path"], "acme.paper", "{r}");
    assert_eq!(changes["removed"][0]["path"], "acme.ink");
    assert_eq!(std::fs::read(&imported).unwrap(), before);
    args["check"] = json!(false);
    let r = call(&mut s, "screens_import_tokens", args);
    assert_eq!(r["structuredContent"]["changes"], *changes, "{r}");
    let r = call(&mut s, "screens_tokens", json!({}));
    let tokens = r["structuredContent"]["tokens"].as_array().unwrap();
    let paper = tokens.iter().find(|t| t["path"] == "acme.paper").unwrap();
    assert_eq!(paper["inferred"], "measured in a screenshot");
}

#[test]
fn a_design_system_in_several_older_files_is_imported_together() {
    let (tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let write = |name: &str, doc: Json| {
        std::fs::write(tmp.path().join(name), doc.to_string()).unwrap();
        format!("../{name}")
    };
    let semantic = write(
        "a-semantic.json",
        json!({ "acme": { "text": { "value": "{acme.gray}" } } }),
    );
    let colors = write(
        "colors.json",
        json!({ "acme": { "gray": { "value": "#111111" } } }),
    );
    // On its own it refers to nothing.
    let r = call(&mut s, "screens_import_tokens", json!({ "file": semantic }));
    assert_eq!(r["isError"], true, "{r}");
    let both = json!({ "files": [semantic, colors] });
    let r = call(&mut s, "screens_import_tokens", both.clone());
    assert!(
        r["isError"] == true && r.to_string().contains("name"),
        "{r}"
    );
    let mut named = both;
    named["name"] = json!("acme");
    let r = call(&mut s, "screens_import_tokens", named);
    let got = &r["structuredContent"];
    assert_eq!(
        (&got["file"], &got["tokens"]),
        (&json!("tokens/acme.tokens.json"), &json!(2)),
        "{r}"
    );
}

#[test]
fn css_that_refers_to_another_file_is_imported() {
    let (tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let write = |name: &str, css: &str| {
        std::fs::write(tmp.path().join(name), css).unwrap();
        format!("../{name}")
    };
    let theme = write(
        "theme.css",
        ":root { --acme-link: var(--acme-blue); --acme-ink: #111111 }",
    );
    let base = write("base.css", ":root { --acme-blue: #2457f5 }");
    let r = call(&mut s, "screens_import_tokens", json!({ "file": theme }));
    assert_eq!(r["isError"], false, "{r}");
    let got = &r["structuredContent"];
    assert_eq!(got["tokens"], 1);
    assert!(got["skipped"].to_string().contains("`acme.blue`"), "{r}");
    let both = json!({ "files": [theme, base], "name": "acme" });
    let r = call(&mut s, "screens_import_tokens", both);
    let got = &r["structuredContent"];
    assert_eq!(
        (&got["tokens"], &got["skipped"]),
        (&json!(3), &json!([])),
        "{r}"
    );
}

#[test]
fn dark_files_are_imported_as_a_mode() {
    let (tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let write = |name: &str, page: &str| {
        let doc = json!({ "acme": { "page": { "value": page, "type": "color" } } });
        std::fs::write(tmp.path().join(name), doc.to_string()).unwrap();
        format!("../{name}")
    };
    let (light, dark) = (
        write("light.json", "#ffffff"),
        write("dark.json", "#000000"),
    );
    let args = json!({ "file": light, "dark": [dark], "name": "acme" });
    let r = call(&mut s, "screens_import_tokens", args.clone());
    assert_eq!(r["isError"], false, "{r}");
    let got = &r["structuredContent"];
    assert_eq!(
        (&got["tokens"], &got["dark"]["tokens"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(got["dark"]["mode"], "dark");
    assert!(
        got["dark"]["from"][0]
            .as_str()
            .unwrap()
            .ends_with("dark.json")
    );
    let r = call(&mut s, "screens_import_tokens", args);
    assert_eq!(
        r["structuredContent"]["changes"]["changed"],
        json!([]),
        "{r}"
    );
    let args = json!({ "document": {}, "dark": [dark], "name": "acme" });
    let r = call(&mut s, "screens_import_tokens", args);
    assert_eq!(r["isError"], true, "{r}");
}

#[test]
fn an_import_that_adds_errors_is_put_back() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let base = dir.join("tokens/base.tokens.json");
    let before = std::fs::read(&base).unwrap();
    // The text on most screens becomes the color of what is behind it.
    let mut tokens: Json = serde_json::from_slice(&before).unwrap();
    tokens["color"]["text"]["primary"] = json!({ "$value": "{color.neutral.0}" });
    let mut args = json!({ "document": tokens, "name": "base" });
    // It doesn't say it was imported, so it may be someone's own.
    let r = call(&mut s, "screens_import_tokens", args.clone());
    assert_eq!(r["isError"], true, "{r}");
    assert!(r.to_string().contains("`overwrite`"), "{r}");
    args["overwrite"] = json!(true);
    let r = call(&mut s, "screens_import_tokens", args.clone());
    assert_eq!(r["isError"], true, "{r}");
    assert!(r.to_string().contains("a11y-contrast"), "{r}");
    assert_eq!(std::fs::read(&base).unwrap(), before);

    let mut forced = args;
    forced["force"] = json!(true);
    let r = call(&mut s, "screens_import_tokens", forced);
    assert_eq!(r["isError"], false, "{r}");
    let found = r["structuredContent"]["diagnostics"].as_array().unwrap();
    assert!(found.iter().any(|d| d["code"] == "a11y-contrast"), "{r}");

    let alias = json!({ "a": { "b": { "$value": "{no.such}" } } });
    let r = call(
        &mut s,
        "screens_import_tokens",
        json!({ "document": alias, "name": "new" }),
    );
    assert!(
        r["isError"] == true && r.to_string().contains("no.such"),
        "{r}"
    );
    assert!(!dir.join("tokens/new.tokens.json").exists());
    for bad in [
        json!({}),
        json!({ "document": alias }),
        json!({ "document": alias, "name": "../out" }),
        json!({ "document": [], "name": "new" }),
        json!({ "file": "tokens/base.tokens.json", "document": alias, "name": "new" }),
        json!({ "file": "no-such.css" }),
    ] {
        let r = call(&mut s, "screens_import_tokens", bad.clone());
        assert_eq!(r["isError"], true, "{bad}");
    }
    assert!(!dir.join("out.tokens.json").exists());
}

#[test]
fn selection_reads_what_the_app_shows() {
    let (_tmp, dir) = starter();
    let state = tempfile::tempdir().unwrap();
    let mut s = Server::open(&dir).unwrap();
    s.set_state_dir(Some(state.path().to_path_buf()));

    let r = call(&mut s, "screens_selection", json!({}));
    assert_eq!(
        r["isError"], false,
        "an app that isn't running is not an error"
    );
    assert_eq!(r["structuredContent"]["running"], false);

    let mut app = screens_ffi::Session::open(&dir).unwrap();
    app.set_state_dir(Some(state.path().to_path_buf()));
    app.handle(&json!({ "cmd": "publish_state", "screen": "home", "breakpoint": "md", "selection": ["card"], "active": true }));

    let r = call(&mut s, "screens_selection", json!({}));
    let sc = &r["structuredContent"];
    assert_eq!(sc["running"], true);
    assert_eq!(sc["screen"]["id"], "home");
    assert_eq!(sc["breakpoint"], "md");
    assert_eq!(sc["selection"][0]["id"], "card");
    assert_eq!(sc["selection"][0]["node"]["type"], "frame");
}

/// Wrapping and child order per breakpoint, as an agent sets and reads them.
#[test]
fn wrap_and_child_order_at_a_breakpoint() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let chip = |id: &str| json!({ "id": id, "type": "rect", "width": 40, "height": 40 });
    let row = json!({
        "id": "row", "type": "frame", "width": 100, "layout": { "direction": "row" },
        "children": [chip("x"), chip("y"), chip("z")]
    });
    let mut ok = |tool: &str, args: Json| {
        let r = call(&mut s, tool, args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    ok("screens_add_node", json!({ "screen": "home", "node": row }));
    ok(
        "screens_set",
        json!({ "screen": "home", "node": "row", "field": "layout.wrap", "value": true, "breakpoint": "md" }),
    );
    ok(
        "screens_reorder_node",
        json!({ "screen": "home", "node": "z", "index": 0, "breakpoint": "md" }),
    );
    let doc = ok("screens_get_screen", json!({ "screen": "home" }));
    assert_eq!(
        doc["document"]["breakpoints"]["md"]["overrides"]["row"],
        json!({ "childOrder": ["z", "x", "y"], "layout": { "wrap": true } })
    );
    let mut rows = |bp: Option<&str>| {
        let r = ok(
            "screens_inspect_screen",
            json!({ "screen": "home", "breakpoint": bp }),
        );
        let top = r["screen"]["children"].as_array().unwrap().clone();
        let row = top.into_iter().find(|n| n["id"] == "row").unwrap();
        let kids = row["children"].as_array().unwrap().iter();
        kids.map(|n| {
            (
                n["id"].as_str().unwrap().to_owned(),
                n["rect"]["y"] == row["rect"]["y"],
            )
        })
        .collect::<Vec<_>>()
    };
    let is = |v: &[(&str, bool)]| {
        v.iter()
            .map(|(a, b)| (a.to_string(), *b))
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(None), is(&[("x", true), ("y", true), ("z", true)]));
    assert_eq!(
        rows(Some("md")),
        is(&[("z", true), ("x", true), ("y", false)])
    );
    // `childOrder` sets it whole, and null goes back.
    ok(
        "screens_set",
        json!({ "screen": "home", "node": "row", "field": "childOrder", "value": ["y", "x", "z"], "breakpoint": "md" }),
    );
    let r = call(
        &mut s,
        "screens_set",
        json!({ "screen": "home", "node": "row", "field": "childOrder", "value": ["nope"], "breakpoint": "md" }),
    );
    assert_eq!(r["isError"], true, "{r}");
    let r = call(
        &mut s,
        "screens_reorder_node",
        json!({ "screen": "home", "node": "z", "index": null, "breakpoint": "md" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let doc = call(&mut s, "screens_get_screen", json!({ "screen": "home" }));
    assert_eq!(
        doc["structuredContent"]["document"]["breakpoints"]["md"]["overrides"]["row"],
        json!({ "layout": { "wrap": true } })
    );
}

#[test]
fn modes_can_be_listed_previewed_and_set() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let project = call(&mut s, "screens_project", json!({}));
    let collection = &project["structuredContent"]["collections"][0];
    assert_eq!(collection["name"], "color-mode");
    assert_eq!(collection["modes"], json!(["light", "dark"]));

    let dark = json!({ "color-mode": "dark" });
    let file = dir.join("screens/home.json");
    let before = std::fs::read(&file).unwrap();
    let light_png = call(&mut s, "screens_render", json!({ "screen": "home" }));
    let dark_png = call(
        &mut s,
        "screens_render",
        json!({ "screen": "home", "modes": dark }),
    );
    assert_eq!(dark_png["isError"], false);
    assert_ne!(light_png["content"], dark_png["content"]);
    let seen = call(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home", "modes": dark }),
    );
    assert_eq!(
        seen["structuredContent"]["screen"]["modes"],
        json!({ "color-mode": "dark", "density": "comfortable" })
    );
    assert_eq!(
        std::fs::read(&file).unwrap(),
        before,
        "looking writes nothing"
    );
    let bad = json!({ "screen": "home", "modes": { "color-mode": "dim" } });
    let r = call(&mut s, "screens_render", bad);
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"].as_str().unwrap().contains("dark"),
        "{r}"
    );

    let set = json!({ "screen": "home", "collection": "color-mode", "mode": "dark" });
    let r = call(&mut s, "screens_set_mode", set);
    assert_eq!(r["isError"], false, "{r}");
    let now = call(&mut s, "screens_render", json!({ "screen": "home" }));
    assert_eq!(now["content"], dark_png["content"]);
    let clear = json!({ "screen": "home", "collection": "color-mode", "mode": null });
    assert_eq!(call(&mut s, "screens_set_mode", clear)["isError"], false);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn vector_tools() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    for (id, x) in [("a", 300), ("b", 320)] {
        let r = call(
            &mut s,
            "screens_add_node",
            json!({ "screen": "home", "node": { "id": id, "type": "ellipse", "x": x, "y": 40, "width": 40, "height": 40, "fill": "{color.accent.default}" } }),
        );
        assert_ne!(r["isError"], true, "{r}");
    }
    for (name, args) in [
        (
            "screens_combine",
            json!({ "screen": "home", "nodes": ["a", "b"], "op": "union" }),
        ),
        (
            "screens_edit_path",
            json!({ "screen": "home", "node": "a", "edits": [{ "op": "move", "points": [[0, 0]], "dx": 2, "dy": 0 }] }),
        ),
        (
            "screens_import_svg",
            json!({ "screen": "home", "id": "icon", "svg": "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><path d='M0 0h8v8z'/></svg>", "ink": "{color.text.primary}", "x": 300, "y": 90 }),
        ),
    ] {
        let r = call(&mut s, name, args);
        assert_ne!(r["isError"], true, "{name}: {r}");
    }
    let r = call(
        &mut s,
        "screens_export_svg",
        json!({ "screen": "home", "node": "a" }),
    );
    assert!(r.to_string().contains("<svg"), "{r}");

    // An edit that names a point the path doesn't have says so.
    let r = call(
        &mut s,
        "screens_edit_path",
        json!({ "screen": "home", "node": "a", "edits": [{ "op": "delete", "points": [[0, 99]] }] }),
    );
    assert_eq!(r["isError"], true, "{r}");
}

#[test]
fn screens_can_be_read_in_another_language() {
    let (_dir, root) = starter();
    let home = root.join("screens/home.json");
    let text = std::fs::read_to_string(&home).unwrap();
    std::fs::write(&home, text.replace("Welcome back", "{strings.hi}")).unwrap();
    std::fs::create_dir(root.join("strings")).unwrap();
    for (locale, hi) in [("en", "Welcome back"), ("de", "Willkommen")] {
        let file = root.join(format!("strings/{locale}.arb"));
        std::fs::write(file, json!({ "hi": hi }).to_string()).unwrap();
    }
    let mut server = Server::open(&root).unwrap();
    let r = call(&mut server, "screens_project", json!({}));
    assert_eq!(
        r["structuredContent"]["locales"],
        json!([
            { "locale": "en", "source": true, "rightToLeft": false },
            { "locale": "de", "source": false, "rightToLeft": false }
        ])
    );
    let german = json!({ "screen": "home", "locale": "de" });
    for tool in [
        "screens_inspect_screen",
        "screens_a11y",
        "screens_export_svg",
    ] {
        let r = call(&mut server, tool, german.clone());
        assert_eq!(r["isError"], false, "{tool}: {r}");
        assert!(r.to_string().contains("Willkommen"), "{tool}");
    }
    let picture = |server: &mut Server, args: Json| {
        call(server, "screens_render", args)["content"][0]["data"].clone()
    };
    let source = picture(&mut server, json!({ "screen": "home" }));
    assert_ne!(picture(&mut server, german), source);
    let args = json!({ "screens": ["home"], "breakpoints": false, "allLocales": true, "scale": 1 });
    let r = call(&mut server, "screens_export", args);
    let images = r["structuredContent"]["images"].as_array().unwrap();
    let names: Vec<_> = images.iter().map(|i| &i["image"]).collect();
    assert_eq!(names, ["home.png", "home.de.png"]);

    for bad in [json!("fr"), json!("ar"), json!(3)] {
        let r = call(
            &mut server,
            "screens_a11y",
            json!({ "screen": "home", "locale": bad }),
        );
        assert_eq!(r["isError"], true, "{r}");
    }
}

#[test]
fn component_usages_lists_every_place() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(
        &mut s,
        "screens_component_usages",
        json!({ "component": "button" }),
    );
    assert_eq!(r["isError"], false);
    let reply = &r["structuredContent"];
    let places: Vec<(&str, &str)> = reply["uses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["in"].as_str().unwrap(), p["id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        places,
        [
            ("screen", "home"),
            ("screen", "settings"),
            ("screen", "whats-new"),
            ("template", "form")
        ]
    );
    // Nothing but the uses, and no empty fields.
    assert_eq!(reply.as_object().unwrap().len(), 1);
    assert!(!r["content"][0]["text"].as_str().unwrap().contains("null"));

    let blank = json!({ "format": "screens/0", "id": "spare", "name": "Spare", "root": { "id": "spare", "type": "frame" } });
    std::fs::write(dir.join("components/spare.json"), blank.to_string()).unwrap();
    let r = call(
        &mut s,
        "screens_component_usages",
        json!({ "component": "spare" }),
    );
    assert_eq!(r["structuredContent"], json!({ "uses": [] }));

    let r = call(
        &mut s,
        "screens_component_usages",
        json!({ "component": "nope" }),
    );
    assert_eq!(r["isError"], true);
    assert_eq!(r["content"][0]["text"], "component `nope` does not exist");
}

#[test]
fn agents_are_told_which_screen_is_final() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let r = call(
        &mut s,
        "screens_new_screen",
        json!({ "area": "exploration", "from": "home", "id": "home-b", "name": "Home B" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let mut read = |tool: &str, args: Json| call(&mut s, tool, args)["structuredContent"].clone();
    // Also when only part of the screen is read.
    for tool in ["screens_get_screen", "screens_inspect_screen"] {
        for depth in [json!(null), json!(1)] {
            let r = read(tool, json!({ "screen": "home-b", "depth": depth }));
            assert_eq!(r["area"], "exploration", "{tool}");
            assert_eq!(r["explores"], "home", "{tool}");
            let r = read(tool, json!({ "screen": "home", "depth": depth }));
            assert_eq!(r["area"], "production", "{tool}");
            assert_eq!(r["explorations"], json!(["home-b"]), "{tool}");
        }
    }
    let project = read("screens_project", json!({}));
    assert_eq!(project["explorations"][0]["id"], "home-b");
    assert_eq!(project["explorations"][0]["explores"], "home");
}

/// An agent makes a screen translatable, then translates it.
#[test]
fn agents_can_extract_and_translate_strings() {
    let (_dir, root) = starter();
    let mut server = Server::open(&root).unwrap();
    let mut ok = |tool: &str, args: Json| {
        let r = call(&mut server, tool, args);
        assert_eq!(r["isError"], false, "{tool}: {r}");
        r["structuredContent"].clone()
    };
    assert_eq!(ok("screens_strings", json!({}))["strings"], json!([]));
    let list = json!([
        { "node": "title", "id": "welcome" },
        { "node": "sign-in", "field": "props.label", "id": "sign_in" }
    ]);
    ok(
        "screens_extract_strings",
        json!({ "screen": "home", "strings": list }),
    );
    let read = ok("screens_get_screen", json!({ "screen": "home" }));
    let words = json!({ "sign_in": "Sign in", "welcome": "Welcome back" });
    assert_eq!(read["strings"], words);
    // Only those in the part that is read.
    let part = ok(
        "screens_get_screen",
        json!({ "screen": "home", "node": "title" }),
    );
    assert_eq!(part["strings"], json!({ "welcome": "Welcome back" }));

    let todo = json!({ "locale": "de", "todo": true });
    let left = ok("screens_strings", todo.clone())["strings"].clone();
    assert_eq!(
        left[0],
        json!({ "id": "sign_in", "text": "Sign in", "todo": "untranslated", "uses": 1 })
    );
    let german = json!({ "welcome": "Willkommen zurück", "sign_in": "Anmelden" });
    ok(
        "screens_set_strings",
        json!({ "locale": "de", "strings": german }),
    );
    assert_eq!(ok("screens_strings", todo.clone())["strings"], json!([]));
    let read = ok("screens_a11y", json!({ "screen": "home", "locale": "de" }));
    assert!(
        read.to_string().contains("Willkommen zurück") && read.to_string().contains("Anmelden")
    );
    let r = ok(
        "screens_set_strings",
        json!({ "strings": { "welcome": "Hello again" } }),
    );
    assert_eq!(r["diagnostics"][0]["code"], "string-stale", "{r}");
    assert_eq!(ok("screens_strings", todo)["strings"][0]["todo"], "stale");

    // Agents see what doesn't fit in a language, and nothing when all does.
    let inspect = json!({ "screen": "home", "locale": "de" });
    assert!(
        ok("screens_inspect_screen", inspect.clone())
            .get("textProblems")
            .is_none()
    );
    let long =
        json!({ "locale": "de", "strings": { "welcome": "Donaudampfschifffahrtsgesellschaft" } });
    ok("screens_set_strings", long);
    let r = ok("screens_inspect_screen", inspect);
    assert_eq!(r["textProblems"][0]["code"], "text-broken-word", "{r}");
    // So do the check of the project and the reply to an edit.
    let wide = json!({ "screen": "home", "node": "title", "field": "width", "value": 200 });
    for r in [ok("screens_validate", json!({})), ok("screens_set", wide)] {
        let broken = |d: &&serde_json::Value| d["code"] == "text-broken-word";
        let found = r["diagnostics"].as_array().unwrap().iter().find(broken);
        assert_eq!(found.unwrap()["locale"], "de", "{r}");
    }

    // Plain text does not take a reference's place by mistake.
    let mut set = json!({ "screen": "home", "node": "title", "field": "text", "value": "Hi" });
    let r = call(&mut server, "screens_set", set.clone());
    assert_eq!(r["isError"], true);
    assert!(r.to_string().contains("{strings.welcome}"), "{r}");
    set["force"] = json!(true);
    assert_eq!(call(&mut server, "screens_set", set)["isError"], false);
    let back =
        json!({ "screen": "home", "node": "title", "field": "text", "value": "{strings.welcome}" });
    assert_eq!(call(&mut server, "screens_set", back)["isError"], false);

    // One that a layer uses stays, and a bad one in a list undoes the rest.
    let files = || {
        ["home.json", "../strings/en.arb", "../strings/de.arb"]
            .map(|f| std::fs::read_to_string(root.join("screens").join(f)).unwrap())
    };
    let now = files();
    let r = call(
        &mut server,
        "screens_set_strings",
        json!({ "strings": { "welcome": null } }),
    );
    assert!(
        r["isError"] == true && r.to_string().contains("unknown-string"),
        "{r}"
    );
    let list = json!([{ "node": "subtitle", "id": "subtitle" }, { "node": "nope", "id": "x" }]);
    let r = call(
        &mut server,
        "screens_extract_strings",
        json!({ "screen": "home", "strings": list }),
    );
    assert_eq!(r["isError"], true, "{r}");
    assert_eq!(files(), now);
}

/// The text of a component is translated on every screen that uses it.
#[test]
fn agents_can_extract_strings_from_a_component() {
    let (_dir, root) = starter();
    let mut server = Server::open(&root).unwrap();
    let list = json!([
        { "node": "back-label", "id": "nav_back" },
        { "node": "back", "field": "a11y.label", "id": "nav_back" },
        { "prop": "title", "id": "nav_title" }
    ]);
    let args = json!({ "component": "nav-bar", "strings": list });
    let r = call(&mut server, "screens_extract_strings", args.clone());
    assert_eq!(r["isError"], false, "{r}");
    let german = json!({ "locale": "de", "strings": { "nav_back": "Zurück" } });
    call(&mut server, "screens_set_strings", german);
    for screen in ["settings", "whats-new"] {
        let read = json!({ "screen": screen, "locale": "de" });
        let r = call(&mut server, "screens_a11y", read);
        assert!(r.to_string().contains("Zurück"), "{r}");
    }
    let r = call(&mut server, "screens_extract_strings", args);
    assert!(
        r["isError"] == true && r.to_string().contains("already shows a string"),
        "{r}"
    );
}

#[test]
fn an_exploration_is_checked_and_promoted() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    call(
        &mut s,
        "screens_new_screen",
        json!({ "area": "exploration", "from": "home", "id": "home-b", "name": "Home B" }),
    );
    let mut promote = |args: Json| {
        let r = call(&mut s, "screens_promote", args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    let mut r = promote(json!({ "screen": "home-b", "asNew": true, "check": true }));
    // Without the design's font on this computer, there is a warning.
    let diagnostics = r["diagnostics"].take();
    let mut severities = diagnostics.as_array().unwrap().iter();
    assert!(
        severities.all(|d| d["severity"] == "warning"),
        "{diagnostics}"
    );
    assert_eq!(
        r,
        json!({ "screen": "home-b", "replaces": false, "replacedChanged": false, "ready": true, "diagnostics": null })
    );
    let r = promote(json!({ "screen": "home-b", "asNew": true }));
    assert_eq!(r["file"], "screens/home-b.json");
    assert!(!dir.join("explorations/home-b.json").exists());
}

#[test]
fn sections_are_made_changed_and_read() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let mut ok = |name: &str, args: Json| {
        let r = call(&mut s, name, args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    let r = ok(
        "screens_new_section",
        json!({ "name": "Main flow", "screens": ["home"], "notes": { "goal": { "text": "Keep it short" } } }),
    );
    assert_eq!(r["section"]["id"], "main-flow");
    ok(
        "screens_set_section",
        json!({ "section": "main-flow", "add": ["settings"], "notes": { "goal": { "after": "home" } } }),
    );
    ok(
        "screens_reorder_section",
        json!({ "section": "main-flow", "index": 0 }),
    );
    let r = ok("screens_project", json!({}));
    assert_eq!(
        r["sections"],
        json!([{ "id": "main-flow", "name": "Main flow", "file": "sections/main-flow.json", "screens": ["home", "settings"], "columns": null,
            "notes": [{ "id": "goal", "text": "Keep it short", "after": "home" }] }])
    );
    assert_eq!(r["screens"][1]["section"], "main-flow");
    ok("screens_remove_section", json!({ "section": "main-flow" }));
    assert!(!dir.join("sections/main-flow.json").exists());
    let r = call(
        &mut s,
        "screens_set_section",
        json!({ "section": "main-flow", "name": "X" }),
    );
    assert_eq!(r["isError"], true);
}

#[test]
fn a_screen_is_placed_in_a_section_and_a_note_gets_an_id() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let mut ok = |name: &str, args: Json| {
        let r = call(&mut s, name, args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    ok(
        "screens_new_section",
        json!({ "name": "Main", "screens": ["home"] }),
    );
    let mut place = |section: Json, index: usize| {
        let r = ok(
            "screens_place_screen",
            json!({ "screen": "settings", "section": section, "index": index }),
        );
        let screens = ok("screens_project", json!({}))["screens"].clone();
        let ids = screens.as_array().unwrap().iter().map(|s| s["id"].clone());
        let mut ids: Vec<Json> = ids.collect();
        ids.retain(|id| id == "home" || id == "settings");
        (r["section"]["screens"].clone(), json!(ids))
    };
    let (first, last) = (json!(["settings", "home"]), json!(["home", "settings"]));
    assert_eq!(place(json!("main"), 0), (first.clone(), first.clone()));
    assert_eq!(place(json!("main"), 1), (last.clone(), last));
    assert_eq!(place(Json::Null, 0), (Json::Null, first));

    let r = ok(
        "screens_set_section",
        json!({ "section": "main", "addNote": { "text": "Keep it short", "after": "home" } }),
    );
    assert_eq!(
        r["section"]["notes"],
        json!([{ "id": "note", "text": "Keep it short", "after": "home" }])
    );
    // Leaving `section` out is not the same as null.
    for args in [
        json!({ "screen": "home", "index": 0 }),
        json!({ "screen": "home", "section": "gone", "index": 0 }),
    ] {
        let r = call(&mut s, "screens_place_screen", args);
        assert_eq!(r["isError"], true, "{r}");
    }
}

#[test]
fn an_agent_can_set_up_a_project_where_there_is_none() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let package = r#"{ "name": "shop", "dependencies": { "next": "16" } }"#;
    std::fs::write(root.join("package.json"), package).unwrap();
    let mut s = Server::open(&root).unwrap();
    let mut instructions = || {
        let start = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
        let reply = s.handle(&start).unwrap();
        reply["result"]["instructions"].as_str().unwrap().to_owned()
    };
    let before = instructions();
    assert!(before.contains("screens_suggest_setup") && before.len() <= 2000);

    // Every other tool says what to do instead.
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("screens_suggest_setup")
    );

    let r = call(&mut s, "screens_suggest_setup", json!({ "name": "Till" }));
    let suggested = &r["structuredContent"];
    assert_eq!(suggested["found"]["apps"][0]["file"], "package.json");
    assert_eq!(suggested["suggestion"]["setup"]["name"], "Till");
    assert!(!root.join("Till.screens").exists());

    let r = call(
        &mut s,
        "screens_create_project",
        json!({ "start": "form", "tokens": "none" }),
    );
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("start: ")
    );
    let r = call(
        &mut s,
        "screens_suggest_setup",
        json!({ "platforms": ["android"] }),
    );
    let setup = &r["structuredContent"]["suggestion"]["setup"];
    assert_eq!(setup["platforms"], json!(["android"]));
    assert_eq!(setup["minTouchTarget"], 48.0);

    // Token JSON is found by its name, or named by whoever asks.
    let colors = r##"{ "ink": { "value": "#123456" } }"##;
    std::fs::create_dir(root.join("tokens")).unwrap();
    std::fs::write(root.join("tokens/colors.json"), colors).unwrap();
    std::fs::write(root.join("brand.json"), colors).unwrap();
    for (answers, file) in [
        (json!({}), "tokens/colors.json"),
        (json!({ "tokenFiles": ["brand.json"] }), "brand.json"),
    ] {
        let r = call(&mut s, "screens_suggest_setup", answers);
        let r = &r["structuredContent"];
        assert_eq!(r["found"]["tokens"][0]["file"], "tokens/colors.json");
        let files = &r["suggestion"]["setup"]["tokens"]["files"];
        assert!(files[0].as_str().unwrap().ends_with(file), "{files}");
    }
    std::fs::remove_dir_all(root.join("tokens")).unwrap();

    let r = call(&mut s, "screens_suggest_setup", json!({ "colour": "red" }));
    assert_eq!(r["isError"], true, "an unknown answer is not ignored");

    let r = call(&mut s, "screens_create_project", json!({ "name": "Till" }));
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["serving"], true);
    // How to work with a project comes now, once: it wasn't said at the start.
    let rules = r["structuredContent"]["instructions"].as_str().unwrap();
    assert!(rules.contains("narrowest layout"), "{rules}");
    assert_eq!(r["content"][1]["text"], rules);
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["structuredContent"]["name"], "Till");
    assert_eq!(r["structuredContent"]["instructions"], Json::Null);
    let r = call(&mut s, "screens_validate", json!({}));
    // Whether the starter's font is installed depends on the computer.
    let mut problems = r["structuredContent"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter();
    assert!(problems.all(|d| d["code"] == "font-missing"), "{r}");

    // A second one is made next to it, and this server stays with the first.
    let again = json!({ "root": root, "name": "Till" });
    let r = call(&mut s, "screens_create_project", again);
    assert_eq!(r["isError"], true);
    let other = json!({ "root": root, "name": "Other" });
    let r = call(&mut s, "screens_create_project", other);
    assert_eq!(r["structuredContent"]["serving"], false, "{r}");
    assert!(root.join("Other.screens/screens.json").is_file());
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["structuredContent"]["name"], "Till");
}

#[test]
fn a_project_made_elsewhere_is_picked_up() {
    let (tmp, dir) = starter();
    let later = tmp.path().join("later.screens");
    let mut s = Server::open(&later).unwrap();
    assert_eq!(call(&mut s, "screens_project", json!({}))["isError"], true);
    copy_dir(&dir, &later);
    assert_eq!(call(&mut s, "screens_project", json!({}))["isError"], false);

    // One that can't be read is still an error at the start.
    std::fs::write(dir.join("screens.json"), "{").unwrap();
    assert!(Server::open(&dir).is_err());
}

#[test]
fn a_new_session_opens_the_project_made_for_the_app() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("web");
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
    std::fs::create_dir_all(&app).unwrap();
    let mut s = Server::open(&app).unwrap();
    let r = call(&mut s, "screens_create_project", json!({ "name": "Till" }));
    assert_eq!(r["isError"], false, "{r}");

    // Started in the app's folder again, with the project next to it.
    let mut s = Server::open(&app).unwrap();
    let start = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
    let reply = s.handle(&start).unwrap();
    let rules = reply["result"]["instructions"].as_str().unwrap();
    assert!(rules.contains("narrowest layout"), "{rules}");
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["structuredContent"]["name"], "Till", "{r}");
    assert_eq!(r["structuredContent"]["instructions"], Json::Null);

    // With a second one it can't tell which is meant, so it says so.
    let r = call(&mut s, "screens_create_project", json!({ "name": "Other" }));
    assert_eq!(r["structuredContent"]["serving"], false, "{r}");
    let mut s = Server::open(&app).unwrap();
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["isError"], true);
    let text = r["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Till.screens") && text.contains("Other.screens"),
        "{text}"
    );

    // One that can't be read leaves the tools that set one up working.
    std::fs::remove_dir_all(tmp.path().join("Other.screens")).unwrap();
    std::fs::write(tmp.path().join("Till.screens/screens.json"), "{").unwrap();
    let mut s = Server::open(&app).unwrap();
    let r = call(&mut s, "screens_project", json!({}));
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Till.screens"),
        "{r}"
    );
    let r = call(&mut s, "screens_suggest_setup", json!({}));
    assert_eq!(r["isError"], false, "{r}");
}

#[test]
fn agents_find_and_fill_slots() {
    let (_dir, root) = starter();
    let mut s = Server::open(&root).unwrap();
    let r = call(&mut s, "screens_project", json!({}));
    let components = r["structuredContent"]["components"].as_array().unwrap();
    let group = components.iter().find(|c| c["id"] == "list-group").unwrap();
    assert_eq!(group["slots"]["rows"]["node"], "rows");

    let row = |id: &str| json!({ "id": id, "type": "instance", "component": "list-row", "width": "fill" });
    let mut edit = |tool: &str, mut args: Json| {
        args["screen"] = json!("settings");
        let r = call(&mut s, tool, args);
        assert_eq!(r["isError"], false, "{r}");
    };
    edit(
        "screens_add_node",
        json!({ "node": row("email"), "parent": "app-section", "slot": "rows", "index": 1 }),
    );
    edit(
        "screens_move_into",
        json!({ "node": "plan", "parent": "app-section", "slot": "rows", "index": 0 }),
    );
    edit(
        "screens_reorder_node",
        json!({ "node": "email", "index": 0 }),
    );

    let r = call(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "settings", "node": "app-section/rows", "depth": 1 }),
    );
    let rows = &r["structuredContent"]["screen"]["children"][0];
    assert_eq!(
        rows["slot"],
        json!({ "name": "rows", "direction": "column" })
    );
    let ids: Vec<_> = rows["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["id"])
        .collect();
    assert_eq!(ids[..3], ["email", "plan", "notifications"]);
    let r = call(
        &mut s,
        "screens_add_node",
        json!({ "screen": "settings", "node": row("x"), "parent": "sign-out", "slot": "rows" }),
    );
    assert_eq!(r["isError"], true, "{r}");
}

#[test]
fn text_is_shown_larger_in_renders_and_exports() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let before = std::fs::read(dir.join("screens/settings.json")).unwrap();
    let plain = call(&mut s, "screens_render", json!({ "screen": "settings" }));
    assert_eq!(plain["content"].as_array().unwrap().len(), 1);
    // Rows have a fixed height, too low for this size in any font.
    let args = json!({ "screen": "settings", "textScale": 4 });
    let large = call(&mut s, "screens_render", args);
    assert_eq!(large["isError"], false, "{large}");
    assert_ne!(large["content"][0]["data"], plain["content"][0]["data"]);
    let said = large["content"][1]["text"].as_str().unwrap();
    assert!(said.contains("text-clipped"), "{said}");

    let args =
        json!({ "screens": ["settings"], "breakpoints": false, "scale": 1, "addTextScales": [2] });
    let r = call(&mut s, "screens_export", args);
    assert_eq!(r["isError"], false, "{r}");
    let images = r["structuredContent"]["images"].as_array().unwrap();
    let names: Vec<_> = images.iter().map(|i| &i["image"]).collect();
    assert_eq!(names, ["settings.png", "settings.text-200.png"]);
    assert_eq!(images[1]["textScale"], 2.0);
    let r = call(
        &mut s,
        "screens_export",
        json!({ "screens": ["settings"], "breakpoints": false, "scale": 1, "textScale": 1.5 }),
    );
    let image = &r["structuredContent"]["images"][0]["image"];
    assert_eq!(image, "settings.text-150.png");

    for bad in [
        json!({ "textScale": 9 }),
        json!({ "textScale": "2" }),
        json!({ "addTextScales": 2 }),
        json!({ "addTextScales": ["2"] }),
    ] {
        let r = call(&mut s, "screens_export", bad);
        assert_eq!(r["isError"], true, "{r}");
    }
    let bad = json!({ "screen": "settings", "textScale": 0 });
    assert_eq!(call(&mut s, "screens_render", bad)["isError"], true);
    let after = std::fs::read(dir.join("screens/settings.json")).unwrap();
    assert_eq!(before, after);
}

#[test]
fn agents_read_and_design_states_and_behavior() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let ok = |s: &mut Server, name: &str, args: Json| {
        let r = call(s, name, args);
        assert_eq!(r["isError"], false, "{name}: {r}");
        r["structuredContent"].clone()
    };
    let refused = |s: &mut Server, name: &str, args: Json| {
        let r = call(s, name, args);
        assert_eq!(r["isError"], true, "{name}: {r}");
        r["content"][0]["text"].as_str().unwrap().to_owned()
    };
    // The look first, which adds the state.
    let set = |state: &str, value: Json| json!({ "screen": "home", "node": "title", "field": "text", "value": value, "state": state });
    ok(
        &mut s,
        "screens_set",
        set("error", json!("Something went wrong")),
    );
    let e = refused(&mut s, "screens_set", set("my-own", json!("Hm")));
    assert!(e.contains("needs a `when`"), "{e}");
    let e = refused(
        &mut s,
        "screens_set",
        json!({ "screen": "home", "node": "title", "field": "style.color", "value": "{color.surface.subtle}", "state": "error" }),
    );
    assert!(e.contains("contrast") && e.contains("error"), "{e}");
    let mut both = set("error", json!("x"));
    both["breakpoint"] = json!("md");
    let e = refused(&mut s, "screens_set", both);
    assert!(e.contains("leave out"), "{e}");
    ok(
        &mut s,
        "screens_add_node",
        json!({ "screen": "home", "state": "error", "parent": "content", "node": { "id": "why", "type": "text", "text": "Check your connection", "style": { "color": "{color.text.primary}", "typography": "{typography.body}" } } }),
    );
    ok(
        &mut s,
        "screens_set_state",
        json!({ "screen": "home", "name": "error", "when": "Loading failed.", "announce": "Something went wrong", "focus": "title" }),
    );
    ok(
        &mut s,
        "screens_set_state",
        json!({ "screen": "home", "name": "offline", "when": "No connection." }),
    );
    ok(
        &mut s,
        "screens_set_behavior",
        json!({ "screen": "home", "node": "title", "action": "Tries again.", "shows": "error", "screenNotes": ["The page scrolls."] }),
    );
    let e = refused(
        &mut s,
        "screens_set_behavior",
        json!({ "screen": "home", "node": "title", "shows": "gone" }),
    );
    assert!(e.contains("no state `gone`"), "{e}");
    let e = refused(
        &mut s,
        "screens_remove_state",
        json!({ "screen": "home", "name": "error" }),
    );
    assert!(e.contains("no state `error`"), "{e}");

    let doc = ok(&mut s, "screens_get_screen", json!({ "screen": "home" }));
    assert_eq!(
        doc["document"]["behavior"]["layers"]["title"]["shows"],
        "error"
    );
    let project = ok(&mut s, "screens_project", json!({}));
    let home = project["screens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "home")
        .unwrap();
    assert_eq!(
        home["states"],
        json!({ "error": "designed", "offline": "described" })
    );

    let base = ok(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home" }),
    );
    assert!(base.get("state").is_none() && base.get("document").is_none());
    assert_eq!(base["states"]["loading"], "notMentioned");
    let shown = ok(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home", "state": "error", "breakpoint": "md" }),
    );
    assert_eq!(shown["state"], "error");
    assert!(
        shown["overrides"]["why"]["visible"] == true,
        "{}",
        shown["overrides"]
    );
    assert!(
        shown["document"]
            .to_string()
            .contains("Something went wrong")
    );
    let e = refused(
        &mut s,
        "screens_inspect_screen",
        json!({ "screen": "home", "state": "offline" }),
    );
    assert!(e.contains("no design yet"), "{e}");

    let heard = ok(
        &mut s,
        "screens_a11y",
        json!({ "screen": "home", "state": "error" }),
    );
    assert_eq!(heard["arrival"]["announce"], "Something went wrong");
    assert_eq!(heard["arrival"]["focus"]["node"], "title");
    let r = |state: Json| json!({ "screen": "home", "state": state });
    let (plain, error) = (
        call(&mut s, "screens_render", r(json!(null))),
        call(&mut s, "screens_render", r(json!("error"))),
    );
    assert_ne!(plain["content"][0]["data"], error["content"][0]["data"]);
    let out = ok(
        &mut s,
        "screens_export",
        json!({ "screens": ["home"], "allStates": true, "breakpoints": false }),
    );
    assert_eq!(out["images"].as_array().unwrap().len(), 2);
    assert_eq!(out["images"][1]["image"], "home+error.png");

    ok(
        &mut s,
        "screens_set_behavior",
        json!({ "screen": "home", "node": "title", "shows": null }),
    );
    ok(
        &mut s,
        "screens_remove_state",
        json!({ "screen": "home", "name": "error" }),
    );
}

/// An edit that works on every state at once must not look as if it was made in one.
#[test]
fn commands_that_know_no_states_refuse_one() {
    let (_tmp, dir) = starter();
    let mut session = screens_ffi::Session::open(&dir).unwrap();
    for cmd in ["group", "ungroup", "write_screen", "move_into"] {
        let reply = session.handle(&json!({ "cmd": cmd, "screen": "home", "state": "error" }));
        assert!(
            reply["error"]
                .as_str()
                .unwrap()
                .contains("leave out `state`"),
            "{reply}"
        );
    }
}

/// A component made with the tools can be given every look with them too.
#[test]
fn agents_can_design_component_states() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let mut done = |name: &str, args: Json| {
        let r = call(&mut s, name, args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    done(
        "screens_add_node",
        json!({ "screen": "home", "parent": "content", "node": {
            "id": "email", "type": "frame", "width": "fill", "height": "hug",
            "layout": { "direction": "column", "gap": "{space.sm}" },
            "a11y": { "role": "textfield", "label": "Email" },
            "children": [
                { "id": "label", "type": "text", "text": "Email",
                  "style": { "color": "{color.text.primary}", "typography": "{typography.body}" } },
                { "id": "box", "type": "rect", "width": "fill", "height": 48, "stroke": "{color.text.primary}" },
                { "id": "error", "type": "text", "text": "Enter an address", "visible": false,
                  "style": { "color": "{color.text.primary}", "typography": "{typography.body}" } }
            ] } }),
    );
    done(
        "screens_create_component",
        json!({ "screen": "home", "node": "email", "id": "text-field", "name": "Text field" }),
    );
    // The field's name follows the label, which can change per instance.
    let name = |s: &Json| s["document"]["root"]["a11y"]["label"].clone();
    let doc = done(
        "screens_get_component",
        json!({ "component": "text-field" }),
    );
    assert_eq!(name(&doc), "{props.label}");
    let set = |field: &str, value: Json| json!({ "component": "text-field", "node": "text-field", "field": field, "value": value });
    done(
        "screens_set_component_field",
        set("a11y.hint", json!("Type it")),
    );
    // Quoted JSON is read as what it says.
    done(
        "screens_set_component_field",
        set("layout.gap", json!("\"{space.md}\"")),
    );
    done(
        "screens_set_component_field",
        set("a11y.hint", json!("null")),
    );
    let doc = done(
        "screens_get_component",
        json!({ "component": "text-field" }),
    );
    let root = &doc["document"]["root"];
    assert_eq!(root["layout"]["gap"], "{space.md}");
    assert_eq!(root["a11y"].get("hint"), None);
    let look = |name: &str, overrides: Json| json!({ "component": "text-field", "name": name, "overrides": overrides });
    let ring = json!({ "outline": { "color": "{color.text.primary}", "offset": 2 } });
    let r = done(
        "screens_set_component_state",
        look("focus", json!({ "box": ring })),
    );
    assert!(!r.to_string().contains("a11y-focus-visible"), "{r}");
    let mut invalid = look(
        "invalid",
        json!({ "box": { "strokeWidth": 2 }, "error": { "visible": true } }),
    );
    invalid["announce"] = json!("Enter an address");
    done("screens_set_component_state", invalid);
    done(
        "screens_set_component_state",
        look("invalid+focus", json!({ "box": { "strokeWidth": 3 } })),
    );

    // A layer given replaces what the state changed on it, and others stay.
    done(
        "screens_set_component_state",
        look(
            "invalid",
            json!({ "box": { "stroke": null, "fill": "{color.surface.subtle}" } }),
        ),
    );
    let read = |doc: &Json| doc["document"]["states"].clone();
    let doc = done(
        "screens_get_component",
        json!({ "component": "text-field" }),
    );
    assert_eq!(
        read(&doc)["invalid"],
        json!({ "announce": "Enter an address", "overrides": {
            "box": { "stroke": null, "fill": "{color.surface.subtle}" }, "error": { "visible": true } } })
    );
    assert_eq!(
        doc["stateOrder"],
        json!(["invalid", "focus", "invalid+focus"])
    );
    done(
        "screens_set_component_state",
        look("invalid", json!({ "box": null })),
    );
    done(
        "screens_remove_component_state",
        json!({ "component": "text-field", "name": "invalid+focus" }),
    );
    let doc = done(
        "screens_get_component",
        json!({ "component": "text-field" }),
    );
    assert_eq!(
        read(&doc)["invalid"]["overrides"],
        json!({ "error": { "visible": true } })
    );
    assert_eq!(read(&doc)["invalid+focus"], Json::Null);
    done(
        "screens_set",
        json!({ "screen": "home", "node": "email", "field": "states", "value": ["invalid", "focus"] }),
    );

    done(
        "screens_set",
        json!({ "screen": "home", "node": "email", "field": "states", "value": "null" }),
    );

    // Mistakes are refused, and leave the file as it was.
    let file = dir.join("components/text-field.json");
    let before = std::fs::read(&file).unwrap();
    for (field, node, why) in [
        ("a11y.label", "text-field", "shows `{props.label}`"),
        ("id", "text-field", "cannot be set"),
        ("fil", "text-field", "unknown field"),
        ("text", "gone", "no layer `gone`"),
    ] {
        let args =
            json!({ "component": "text-field", "node": node, "field": field, "value": "Hi" });
        let r = call(&mut s, "screens_set_component_field", args);
        assert!(
            r["isError"] == true && r.to_string().contains(why),
            "{why}: {r}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
    let mut variant = look("hover", json!({}));
    variant["variants"] = json!({ "size": { "small": { "box": { "strokeWidth": 2 } } } });
    for (args, why) in [
        (
            look("hover", json!({ "nope": { "opacity": 0.5 } })),
            "no layer `nope`",
        ),
        (
            look("hover", json!({ "box": { "fil": "x" } })),
            "state-field",
        ),
        (
            look("hover", json!({ "box": "x" })),
            "must be an object of the fields",
        ),
        (
            look("focus+invalid", json!({ "box": { "strokeWidth": 2 } })),
            "`invalid+focus`",
        ),
        (
            look("busy", json!({ "box": { "strokeWidth": 2 } })),
            "needs a `when`",
        ),
        (
            json!({ "component": "text-field", "name": "hover" }),
            "nothing to change",
        ),
        (
            json!({ "component": "gone", "name": "hover", "overrides": {} }),
            "does not exist",
        ),
        (variant, "`size` is not one"),
    ] {
        let r = call(&mut s, "screens_set_component_state", args);
        assert!(
            r["isError"] == true && r.to_string().contains(why),
            "{why}: {r}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
    let gone = json!({ "component": "text-field", "name": "hover" });
    let r = call(&mut s, "screens_remove_component_state", gone);
    assert!(r.to_string().contains("no state `hover`"), "{r}");
}

/// Agents guess role names such as `textbox`, so the tool lists them all.
#[test]
fn add_node_lists_every_role() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let node = json!({ "id": "x", "type": "rect", "a11y": { "role": "textbox" } });
    let r = call(
        &mut s,
        "screens_add_node",
        json!({ "screen": "home", "node": node }),
    );
    let error = r["content"][0]["text"].as_str().unwrap().to_owned();
    let roles = error.split_once("expected one of ").unwrap().1;
    let list = s
        .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    let tool = tools.iter().find(|t| t["name"] == "screens_add_node");
    let text = tool.unwrap()["description"].as_str().unwrap();
    for role in roles.split('`').skip(1).step_by(2) {
        assert!(text.contains(&format!("`{role}`")), "{role}");
    }
}

/// A text that looks like JSON stays as it is.
#[test]
fn text_that_looks_like_json_is_kept() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    for text in ["42", "\"Hello\""] {
        let args = json!({ "screen": "home", "node": "title", "field": "text", "value": text, "force": true });
        call(&mut s, "screens_set", args);
        let args = json!({ "screen": "home", "node": "title", "field": "text", "value": text });
        let r = call(&mut s, "screens_set", args);
        assert_eq!(r["isError"], false, "{r}");
        let doc = std::fs::read_to_string(dir.join("screens/home.json")).unwrap();
        assert!(doc.contains(&json!(text).to_string()), "{text}");
    }
}

/// A color that is too faint in dark mode can be fixed there.
#[test]
fn agents_can_give_a_token_a_dark_value() {
    let (_tmp, dir) = starter();
    let mut s = Server::open(&dir).unwrap();
    let mut set = |value: Json| {
        let args = json!({ "token": "color.text.primary", "collection": "color-mode", "mode": "dark", "value": value });
        call(&mut s, "screens_set_token_mode", args)
    };
    let file = dir.join("tokens/color-mode/dark.tokens.json");
    let before = std::fs::read(&file).unwrap();
    // Almost black on black: refused, with the file as it was.
    let r = set(json!("#111111"));
    assert!(
        r["isError"] == true && r.to_string().contains("a11y-contrast"),
        "{r}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
    let r = set(json!("#fafafa"));
    assert_eq!(r["isError"], false, "{r}");
    let r = &r["structuredContent"];
    assert_eq!(r["file"], "tokens/color-mode/dark.tokens.json");
    let dark = json!({ "modes": { "color-mode": "dark" } });
    let r = call(&mut s, "screens_tokens", dark);
    let tokens = r["structuredContent"]["tokens"].as_array().unwrap().clone();
    let ink = tokens.iter().find(|t| t["path"] == "color.text.primary");
    assert!(ink.unwrap().to_string().contains("#fafafa"), "{ink:?}");
}
