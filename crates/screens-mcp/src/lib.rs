//! Model Context Protocol server for a Screens project, over stdio.
//!
//! Tools map onto the same JSON command set the Mac app uses, so an agent's
//! edit goes through the same validation as a designer's, and the open app
//! shows it within half a second.
//!
//! Dual-era: answers the legacy `initialize` handshake (2025-11-25 and
//! earlier) and modern per-request `_meta` (2026-07-28 with `server/discover`).

use screens_core::part::Part;
use screens_core::project::MANIFEST_FILE;
use screens_core::setup::projects_near;
use screens_core::strings::{StringFile, string_ids};
use screens_ffi::{Session, remote_command};
use serde_json::{Value as Json, json};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

pub const MODERN_VERSIONS: &[&str] = &["2026-07-28"];
pub const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

/// What an agent should know before its first call. Some clients cut this at about
/// 2,000 characters, so keep it shorter (a test checks) and put anything about one
/// tool in that tool's description. Others, such as GitHub Copilot, leave it out
/// by default, so a rule that matters must be in a tool's description too.
const INSTRUCTIONS: &str = "\
Screens is a design tool whose files are plain JSON in a git repo. Read and edit screens with these tools, not by editing the files.
Start with screens_project, then screens_get_screen for a screen's editable document.
When a request doesn't name its target (\"make this bigger\"), call screens_selection first for what is open and selected in the app, and edit in its `state`, or else at its `breakpoint`. If it finds nothing, ask.
A screen with `area` `exploration` is an idea: `explores` names its final, production screen. Generate code from the production screen unless the user names the exploration; if `explores` is null, ask.
`sections` group screens, such as a flow: a request about one is about its screens, and its `notes` say what the designers want.
Use design tokens (`{color.text.primary}`, `{space.md}`), never raw values. Prefer auto layout frames (`layout`) with `width: \"fill\"` children over absolute positions, and reuse components (`type: \"instance\"`).
Every edit is validated. One that adds errors, including accessibility failures such as low contrast or a missing label, is rolled back: fix them and retry. Check your work with screens_render and screens_a11y.
The base design is the narrowest layout. Pass `breakpoint` to read or edit a wider one: edits there are overrides from that width up, so change only what differs.
Before building a screen in code, read its `states` (what it shows while loading, empty or failing) and `behavior` (what its controls do), and build them too. Pass `state` to read or edit one. Ask about what they leave out; don't guess.
`modes` (such as dark or compact) on a read tool only previews. Save a mode with screens_set_mode; never imitate one with raw values.
Text such as `{strings.title}` is translated: change its words with screens_set_strings, never by writing over the reference. In a project with `locales`, make new text a string with screens_extract_strings.";

/// The same, while there is no project yet.
const SETUP_INSTRUCTIONS: &str = "\
Screens is a design tool whose files are plain JSON in a git repo. There is no project in this server's folder yet, so only two tools work.
Call screens_suggest_setup to look for the user's app and see what a project for it could be. Show the user the name, folder, platforms, tokens and first screens it suggests, and ask what to change.
Once they agree, call screens_create_project with their answers. The other tools then work on the new project: start with screens_project.
If the suggestion lists existing `projects`, ask whether to use one of those instead. The server then has to be started with that project's folder (`screens mcp -C <folder>`).";

pub struct Server {
    /// The folder the server was started with.
    root: PathBuf,
    /// Whether the agent still has to be given [`INSTRUCTIONS`], as there was no
    /// project when it connected.
    owes_instructions: bool,
    /// None while there is no project in that folder.
    session: Option<Session>,
    state_dir: Option<Option<PathBuf>>,
}

/// Reads a `value` that is JSON inside a string, as some clients send it. A
/// field that shows text keeps what looks like JSON, as that can be the text,
/// but not `null`: that would be read out as a word.
fn unquote(args: &mut serde_json::Map<String, Json>) {
    let field = args.get("field").and_then(Json::as_str).unwrap_or_default();
    let is_text = matches!(field, "text" | "name" | "a11y.label" | "a11y.hint")
        || field.starts_with("props.");
    let Some(Json::String(text)) = args.get("value") else {
        return;
    };
    if let Ok(value) = serde_json::from_str::<Json>(text)
        && (!is_text || value.is_null())
    {
        args.insert("value".into(), value);
    }
}

fn tool(
    name: &str,
    description: &str,
    properties: Json,
    required: &[&str],
    read_only: bool,
) -> Json {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
        "annotations": { "readOnlyHint": read_only, "destructiveHint": !read_only && matches!(name, "screens_remove_node" | "screens_remove_breakpoint" | "screens_remove_state" | "screens_remove_component_state" | "screens_promote" | "screens_remove_section" | "screens_detach_library"), "idempotentHint": read_only },
    })
}

pub fn tools() -> Vec<Json> {
    let screen = json!({ "type": "string", "description": "Screen id, from screens_project" });
    let node = json!({ "type": "string", "description": "Node id. Nodes inside component instances cannot be edited directly; edit the instance." });
    let force = json!({ "type": "boolean", "description": "Keep the edit even if it adds validation errors. Avoid unless the user asked." });
    let section = json!({ "type": "string", "description": "Section id, from `sections` in screens_project" });
    let columns = json!({ "type": ["integer", "null"], "minimum": 1, "description": "Screens in a row on the canvas. null leaves it to the app." });
    let notes = json!({
        "type": "object",
        "description": "Notes to add or change, by id, such as {\"goal\": {\"text\": \"Three steps at most\", \"after\": \"welcome\"}}. null deletes one.",
        "additionalProperties": {
            "type": ["object", "null"],
            "properties": {
                "text": { "type": "string", "description": "Needed for a new note. Keep it short; Markdown works for bold, italics, inline code, links and lists" },
                "after": { "type": ["string", "null"], "description": "The screen in the section that it follows. null puts it before the first one." }
            },
            "additionalProperties": false
        }
    });
    let part = json!({ "type": "string", "description": "Layer id. Returns only that layer and what is inside it, with the comments and diagnostics about them. Omit for the whole screen." });
    let depth = json!({ "type": "integer", "minimum": 0, "description": "How many levels of layers to return below the screen, or below `node`. A layer whose children are left out has `childCount` instead. Omit for all levels." });
    let bp = json!({ "type": "string", "description": "Breakpoint name from screens_project (e.g. `md`). Omit for the base design." });
    let bp_edit = json!({ "type": "string", "description": "Breakpoint name from screens_project. The change applies from this breakpoint up and leaves narrower layouts alone; the breakpoint is added to the screen if needed. Omit to edit the base design, which every breakpoint inherits." });
    let state = json!({ "type": "string", "description": "One of the screen's `states`, such as `error`, shown on top of the breakpoint. Omit for its normal design." });
    let state_edit = json!({ "type": "string", "description": "Change the design only in this state, such as `loading` or `empty`, at every width. The state is added to the screen if needed; one with a name of your own needs its `when` from screens_set_state first. Not together with `breakpoint`. Omit for the normal design, which every state builds on." });
    let value = json!({ "type": ["string", "number", "boolean", "array", "object", "null"], "description": "The value as JSON, not JSON inside a string: `[\"disabled\"]`, `16`, `\"fill\"`, or null to remove the field" });
    let modes = json!({ "type": "object", "additionalProperties": { "type": "string" }, "description": "Preview token modes, by collection from screens_project, e.g. {\"color-mode\": \"dark\"}. Replaces the modes the screen uses, for this reply only, and changes no file; frames that set their own mode keep it. Omit to see the modes the screen is set to." });
    let locale = json!({ "type": "string", "description": "Show the screen in this language, e.g. `de`, one of the `locales` in screens_project. Text with no translation stays in the source language. `en-XA` is a test language made from the source text, longer and accented, that shows what translation would break; `ar-XB` is the source text laid out right to left, as Arabic and Hebrew are. Changes no file. Omit for the source language." });
    let root = json!({ "type": "string", "description": "The app's folder, to look in for platforms and design tokens. Nothing outside it is read. Default: the folder this server was started with." });
    let slot = json!({ "type": ["string", "null"], "description": "When `parent` is an instance: the slot of its component to put it in, from screens_project. Can be left out when there is only one. `index` is then among the layers in that slot." });
    let answers = json!({
        "root": root,
        "name": { "type": "string", "description": "The project's name. Default: the app's." },
        "folder": { "type": "string", "description": "The project's own folder, such as `design/app.screens`; a relative one starts at `root`. Default: `<name>.screens` at the top of the git repository around `root`." },
        "apps": { "type": "array", "items": { "type": "string" }, "description": "The apps it is for, by their `file` in `found`. Default: all of them." },
        "platforms": { "type": "array", "items": { "type": "string", "enum": ["ios", "ipados", "android", "macos", "web"] }, "description": "Platforms to design for, the one to design first in front. It sets the size of the first screen: `web` starts at phone width like `ios`, with wider layouts as breakpoints. Default: those of the apps." },
        "tokens": { "type": "string", "enum": ["import", "starter", "none"], "description": "Import the app's tokens, use the starter design system, or start without tokens. Default: import when the app has some, or else starter." },
        "tokenFiles": { "type": "array", "items": { "type": "string" }, "description": "The token files to import, by their `file` in `found`, or any other JSON or CSS file in `root`, by its path from there. One with `darkFor` becomes the dark mode when the file it names is in the list too. Default: the suggested ones." },
        "start": { "type": "string", "enum": ["starter", "form", "list", "blank"], "description": "The first screens: the starter ones, one from a template, or an empty one. All but `blank` need `tokens` `starter`." },
        "linkCode": { "type": "boolean", "description": "Save where the app's code is (`codeRoot`), to check the source files that components name. Default: true when an app was found." }
    });
    let platform = json!({
        "platform": { "type": "string", "enum": ["ios", "ipados", "android", "macos", "web"], "description": "The platform to add" },
        "changes": { "type": "array", "items": { "type": "string" }, "description": "The `id`s of the changes to make, from screens_suggest_platform, such as `breakpoint.lg` or `minTouchTarget`. Default: all of them." }
    });
    let library_path = json!({ "type": "string", "description": "The folder with the design system's `tokens/` and `components/`: a full path, or one relative to the project folder, such as `../acme-design-system`" });
    vec![
        tool(
            "screens_suggest_setup",
            "Look for the user's app and suggest a new Screens project for it. Use it when there is no project yet, or the user wants another. Writes nothing. `found` has the apps, token files and existing `projects` in the folder, each with the file it came from (a token file with `darkFor` is the dark theme of that one, and importing both makes a mode), and `suggestion` the `setup` that screens_create_project would make, the `reasons` for its values, and what is `inTheWay` in its folder. With `tokenHelp`, the app's colors look like they are in files that can't be imported: tell the user, and offer to convert them as the page at its `link` says. Pass the user's answers to see what changes.",
            answers.clone(),
            &[],
            true,
        ),
        tool(
            "screens_create_project",
            "Create a new Screens project. Call screens_suggest_setup first, show the user what it suggests, and create it only once they agree. Takes the same answers; what is left out is suggested again. Never replaces files: it is refused when a project is already in the folder. `serving` is true when the other tools now work on the new project; `instructions` then says how to use them. It is false when this server already had one: to work on the new project, the server has to be started with its `folder`.",
            answers,
            &[],
            false,
        ),
        tool(
            "screens_project",
            "Overview of the project: the design system's breakpoints and token collections with their modes, the languages it has string files for (`locales`), screens and the breakpoints each one uses, `explorations` (ideas, each with the production screen it `explores`), `sections` (named groups of screens in the order shown, with their notes; each screen in one has its id as `section`), components with their typed props, `slots` (places for an instance's own layers) and code bindings (React, SwiftUI...). `repository` is the git repository the project uses, to review and commit in with your own `git`: its `root`, and `local`, true when Screens made it for this project alone. With `surrounding`, the project also sits inside that other repository but doesn't use it: only the person switches, in the Screens app. With `synced`, that service (such as iCloud Drive) copies the repository between computers and can damage it: tell the person before you rely on its history. Start here, and read and edit screens with these tools, not by editing the project's files: every edit is checked.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "screens_selection",
            "What the designer is looking at in the Screens app right now: the open screen, the breakpoint shown (null for the base design) and the selected layers, each with its absolute frame after auto layout (`rect`, in the default modes: the light, dark or compact the designer views is theirs, not the design's), its parent and its stored JSON at that breakpoint (`node`). `area` and `explores` say whether the open screen is final or an exploration of another. Call it first when a request says \"this\", \"here\" or \"the selected...\". Returns `running: false` when no app window has this project open. With several windows open, the one used last is described and the rest are listed in `otherWindows`.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "screens_get_screen",
            "The editable JSON document of a screen, exactly as stored (base design plus `breakpoints` overrides, `states` and `behavior`), plus its current diagnostics, its `area` and, for text that is a reference such as `{strings.title}`, the source text of those `strings` by id. With `area` `exploration`, `explores` is the final screen, the one to generate code from unless the user names the exploration; a `production` screen is final and lists its `explorations`. Before writing code for a screen, read both: `states` says what it shows while loading, empty or failing, and when, and `behavior` what its controls do. Edit with the other tools, or send a full revised document to screens_write_screen. On a large screen, read part of it: `depth` 2 first for an overview, then `node` for the layer you need. A partial document is marked `partial`, has only the overrides of the layers it shows, and cannot be written back.",
            json!({ "screen": screen, "node": part, "depth": depth }),
            &["screen"],
            true,
        ),
        tool(
            "screens_inspect_screen",
            "A screen fully resolved, at its base design or a breakpoint, and in its normal design or a `state`: absolute positions and sizes after auto layout, token values and expanded component instances. Fields a layer leaves out are empty or at their default: `opacity` 1, `radius` 0, `clip` false. `states` says how far each state has got: `designed`, `described` (only when it happens), `notNeeded` or `notMentioned`, which the suggested ones are until the screen says something. At a breakpoint or in a state, `document` is the screen's document with those overrides applied; for the base design's document call screens_get_screen, and for the reading order screens_a11y. On a large screen, read part of it: `depth` 2 first for an overview, then `node` for the layer you need. Use it to check layout or to generate code.",
            json!({ "screen": screen, "node": part, "depth": depth, "breakpoint": bp, "state": state, "modes": modes, "locale": locale }),
            &["screen"],
            true,
        ),
        tool(
            "screens_get_component",
            "The full document of a component: props, slots, variants, states, code bindings and node tree. `states` is how it looks when hovered, focused, disabled and so on; `stateOrder`, which is not in the file, lists them in the order they apply, later ones winning, so build them in that order. A disabled control ignores `hover`, `pressed` and `invalid`. To see the final look of several at once, set `states` on an instance, such as `[\"invalid\", \"focus\"]`, and inspect or render it.",
            json!({ "component": { "type": "string" } }),
            &["component"],
            true,
        ),
        tool(
            "screens_component_usages",
            "Every place that uses a component: screens, other components and templates (`in`), each with the layers that place it. Call it before changing or replacing a component, to see what the change reaches. A layer without `through` is an instance of the component; with it, the layer is an instance of the component `through` names, which has this one inside. `at` lists the only layouts that use it, and `hiddenAt` those that use it but do not show it: breakpoints, or in a component prop values such as `size=small` and states such as `state:focus`, with null for the base design or the default props. `uses` is empty when nothing uses it.",
            json!({ "component": { "type": "string", "description": "Component id, from screens_project" } }),
            &["component"],
            true,
        ),
        tool(
            "screens_tokens",
            "Every design token with its type and resolved value. Use token references like `{color.text.primary}` in documents. Values are those of each collection's default mode unless `modes` says otherwise; a token that modes change lists them in its own `modes`. Pass `field` (such as `radius`, `fill`, `layout.gap`) to get only the tokens meant for that field, most specific first: pick from those. Each token's `fields` lists where it is meant to go; using it elsewhere is the warning `token-scope`. Colors are given as hex; `inSrgb: false` marks one that hex can only come close to. `inferred` says how a value was worked out that was not read from the design system: tell the user when you rely on one. Pass `details` for the exact color in other notations.",
            json!({ "modes": modes, "field": { "type": "string", "description": "A field such as `fill`, `stroke`, `style.color`, `radius`, `strokeWidth`, `layout.gap`, `layout.padding`, `width`, `style.fontSize`" }, "details": { "type": "boolean", "description": "Add each color in OKLCH, Display P3 and HSL, and each token's own `scopes`. Default false: these make the reply about four times longer." } }),
            &[],
            true,
        ),
        tool(
            "screens_strings",
            "Every string in the project's string files, which layers show as `{strings.id}`: its `id`, source `text`, `description` and how many places use it (`uses`). With `locale`, also its `translation` and, when there is work left, `todo`: `untranslated`, or `stale` when the source text changed since. Call it before adding strings, to use an id again when it means the same thing, and before translating.",
            json!({ "locale": { "type": "string", "description": "Language to list translations in, e.g. `de`. It needs no file yet" }, "todo": { "type": "boolean", "description": "Only strings with a `todo`. Needs `locale`. Default false" } }),
            &[],
            true,
        ),
        tool(
            "screens_validate",
            "Check the whole project: format, tokens, components, code links, accessibility, and text that doesn't fit in any language. Returns diagnostics with stable codes.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "screens_a11y",
            "What a screen reader announces on a screen, in reading order, plus accessibility problems (contrast, labels, target sizes, headings). With `state`, `arrival` is what is announced and which layer gets focus when that state appears.",
            json!({ "screen": screen, "breakpoint": bp, "state": state, "modes": modes, "locale": locale }),
            &["screen"],
            true,
        ),
        tool(
            "screens_render",
            "Render a screen to a PNG image so you can see it. With `textScale`, also lists the text that doesn't fit at that size.",
            json!({ "screen": screen, "breakpoint": bp, "state": state, "modes": modes, "locale": locale, "textScale": { "type": "number", "description": "Show all text this many times larger, as for someone who set their device to larger text: 2 is 200%. The layout makes room for it. Changes no file. Default 1", "minimum": 0.5, "maximum": 4 }, "scale": { "type": "number", "description": "Pixel density, default 1", "minimum": 0.25, "maximum": 3 } }),
            &["screen"],
            true,
        ),
        tool(
            "screens_export",
            "Export screenshots for review and handoff: each screen's base design and every breakpoint it defines as PNGs, plus index.json listing them. `allStates` adds every state a screen has a design for, and `state` shows one instead of the normal design. Images show the modes each screen is set to; pass `modes` to choose others, or `allModes` for light, dark and every other mode. `locale` shows another language, and `allLocales` adds every one. `textScale` shows larger text, and `addTextScales` adds images of it; the text that doesn't fit then is in each image's `diagnostics`. With `a11y`, also an annotated copy of each image (elements a screen reader announces, outlined and numbered in reading order) and a Markdown note of the reading order and accessibility issues. Returns what was written.",
            json!({
                "screens": { "type": "array", "items": { "type": "string" }, "description": "Screen ids to export; default every screen, in screen order" },
                "dir": { "type": "string", "description": "Folder to write into, relative to the project folder unless absolute. Default `screenshots`" },
                "scale": { "type": "number", "description": "Pixel density, default 2", "minimum": 0.25, "maximum": 4 },
                "breakpoints": { "type": "boolean", "description": "Include each breakpoint, not just the base design. Default true" },
                "state": { "type": "string", "description": "State to show every image in, such as `error`. Without `screens`, exports only those that have a design for it" },
                "allStates": { "type": "boolean", "description": "Also export each layout in every state the screen has a design for. Not together with `state`. Default false" },
                "modes": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Token modes to show every image in, by collection from screens_project, e.g. {\"color-mode\": \"dark\"}. Replaces the modes the screens use, in the images only; frames that set their own mode keep it" },
                "allModes": { "type": "boolean", "description": "Also export each layout in every other mode, one collection at a time (not every combination). Collections in `modes` stay in that mode. Default false" },
                "locale": { "type": "string", "description": "Language to show every image in, e.g. `de`, or a test language made from the source text: `en-XA` (longer, accented) or `ar-XB` (right to left)" },
                "allLocales": { "type": "boolean", "description": "Also export each layout in every other language the project has, in the modes shown. Not together with `locale`. Default false" },
                "textScale": { "type": "number", "description": "How many times larger to show the text in every image: 2 is 200%. The layout makes room for it. Default 1", "minimum": 0.5, "maximum": 4 },
                "addTextScales": { "type": "array", "items": { "type": "number", "minimum": 0.5, "maximum": 4 }, "description": "Also export each layout with its text at each of these scales, in the modes and language shown, e.g. [2] for one more image at 200%. Default none" },
                "a11y": { "type": "boolean", "description": "Also write accessibility review images and notes. Default false" }
            }),
            &[],
            false,
        ),
        tool(
            "screens_set",
            "Set one field of a node, e.g. `fill`, `text`, `width` (number, `hug` or `fill`), `layout.gap`, `layout.wrap` (true lets children flow onto new lines), `style.color`, `a11y.label`. Dotted paths set nested fields; null removes the field (at a breakpoint, null removes the override so the field is inherited again). The same goes for `state`. With `breakpoint` or `state`, `childOrder` on a frame sets the order of its children from there up or in that state, as a list of their ids. Text that is a string, such as `{strings.title}`, is not replaced with plain text: change its words with screens_set_strings.",
            json!({ "screen": screen, "node": node, "field": { "type": "string" }, "value": value, "state": state_edit, "breakpoint": bp_edit, "force": force }),
            &["screen", "node", "field", "value"],
            false,
        ),
        tool(
            "screens_set_mode",
            "Save which mode of a token collection a design uses, e.g. `color-mode` as `dark`, on a whole screen, or on a frame or instance and everything in it. A `state` can set one only on a frame or instance. The nearest setting wins; without one, the collection's default applies. To only look at a mode, pass `modes` to screens_render or screens_inspect_screen instead.",
            json!({
                "screen": screen,
                "node": { "type": "string", "description": "Frame or instance to set it on; omit for the whole screen" },
                "collection": { "type": "string", "description": "Collection name from screens_project" },
                "mode": { "type": ["string", "null"], "description": "One of the collection's modes, or null to remove the setting and inherit again" },
                "state": state_edit, "breakpoint": bp_edit,
                "force": force
            }),
            &["screen", "collection", "mode"],
            false,
        ),
        tool(
            "screens_move",
            "Move a node by a number of points. Fails for nodes placed by auto layout; reorder those or set `absolute: true`.",
            json!({ "screen": screen, "node": node, "dx": { "type": "number" }, "dy": { "type": "number" }, "state": state_edit, "breakpoint": bp_edit, "force": force }),
            &["screen", "node", "dx", "dy"],
            false,
        ),
        tool(
            "screens_add_node",
            "Insert a node (with any children) into a frame, or at the top level of the screen. See spec/format-v0.md for node fields. Use design tokens such as `{color.text.primary}` and `{space.md}`, not raw values; prefer auto layout (`layout`) to absolute positions; give `a11y.role` one of `button`, `link`, `heading`, `image`, `text`, `textfield`, `checkbox`, `switch`, `radio`, `slider`, `tab`, `list`, `listitem`, `navigation`, `header`, `main`, `footer`, `group` or `none`; and reuse components (`instance`) from screens_project. When a component there has `slots`, put layers in an instance of it by giving the instance as `parent` with `slot`, or in the instance's own `children`, each with its `slot`. Draw vectors as `path` nodes, with SVG path data in `d`, bounds at `x`, `y`, and a `fill` or `stroke`; bring in SVG files with screens_import_svg. Give icons that point along the line, such as a back arrow, `mirror: true`, so they turn around in right-to-left languages.",
            json!({
                "screen": screen,
                "node": { "type": "object", "description": "Node JSON, e.g. {\"id\":\"cta\",\"type\":\"instance\",\"component\":\"button\",\"width\":\"fill\",\"props\":{\"label\":\"Continue\"}}. An instance can show states of its component: `\"states\":[\"disabled\"]`" },
                "parent": { "type": "string", "description": "Id of the frame to insert into, or of an instance whose component has slots; omit for the screen's top level" },
                "slot": slot,
                "index": { "type": "integer", "minimum": 0, "description": "Position among siblings; omit to append" },
                "breakpoint": { "type": "string", "description": "Show the node only from this breakpoint up (it is added hidden to the base design). Omit to add it everywhere." },
                "state": { "type": "string", "description": "Show the node only in this state, such as `error` (it is added hidden to the base design). Not together with `breakpoint`" },
                "force": force
            }),
            &["screen", "node"],
            false,
        ),
        tool(
            "screens_remove_node",
            "Delete a node and everything inside it. With `breakpoint`, hide it from that breakpoint up instead (`visible: false`), and with `state`, only in that state.",
            json!({ "screen": screen, "node": node, "breakpoint": { "type": "string", "description": "Hide instead of delete, from this breakpoint up" }, "state": { "type": "string", "description": "Hide instead of delete, in this state" }, "force": force }),
            &["screen", "node"],
            false,
        ),
        tool(
            "screens_reorder_node",
            "Move a node to a new position among its siblings. Index 0 is the back: later siblings draw on top and come later in auto layout and reading order. In an instance, the siblings are the layers in the same slot. With `breakpoint`, the order changes only from that breakpoint up, and with `state` only in that state, for layers in a frame; without either, the base order changes, which breakpoints and states without an order of their own have too.",
            json!({ "screen": screen, "node": node, "index": { "type": ["integer", "null"], "minimum": 0, "description": "New position among its siblings, hidden ones included, as ordered at the breakpoint. With `breakpoint` or `state`, null puts all of them back in the order they have without it" }, "state": state_edit, "breakpoint": bp_edit, "force": force }),
            &["screen", "node", "index"],
            false,
        ),
        tool(
            "screens_group",
            "Wrap sibling nodes in a new frame that hugs them. Without `direction` the frame has no auto layout and each node keeps where it is drawn. With `direction` it is an auto layout stack that places them in their order, with no gap until you set `layout.gap`; inside an auto layout frame it fills the width or height where one of them did.",
            json!({ "screen": screen, "nodes": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "Ids of nodes in the same frame" }, "id": { "type": "string", "description": "Id for the new frame, unique on the screen" }, "direction": { "type": "string", "enum": ["row", "column"], "description": "Make the new frame an auto layout stack in this direction" }, "force": force }),
            &["screen", "nodes", "id"],
            false,
        ),
        tool(
            "screens_move_into",
            "Move a node into another frame, into a slot of an instance, or out to the top level of the screen (`parent: null`), at a position among the layers there. In an auto layout frame the layout places it; anywhere else it keeps where it is drawn, and a `fill` size becomes the size it has. The layer tree is shared by every breakpoint, so this moves it in all of them. Inside the frame it is already in, this is screens_reorder_node.",
            json!({ "screen": screen, "node": node, "parent": { "type": ["string", "null"], "description": "Id of the frame to move into, or of an instance whose component has slots; null for the top level" }, "slot": slot, "index": { "type": ["integer", "null"], "minimum": 0, "description": "Position among the layers there, hidden ones included, in the order shown at `breakpoint`; null or left out for the end (the front)" }, "breakpoint": { "type": "string", "description": "Read `index` in this breakpoint's order, which it keeps from there up. The move itself is made in every layout" }, "force": force }),
            &["screen", "node", "parent"],
            false,
        ),
        tool(
            "screens_add_auto_layout",
            "Make a frame an auto layout stack. A frame that holds layers switches fixed widths and heights to `hug`, so it grows and shrinks with its content; `fill` sizes stay, and an empty frame keeps its size. Tune it afterwards with screens_set (`layout.gap`, `layout.padding`, `layout.align`, `layout.justify`, `layout.wrap`).",
            json!({ "screen": screen, "node": node, "direction": { "type": "string", "enum": ["row", "column"], "description": "Default `column`" }, "state": state_edit, "breakpoint": bp_edit, "force": force }),
            &["screen", "node"],
            false,
        ),
        tool(
            "screens_edit_path",
            "Change the points of a path layer, in order, with positions in screen points. Points are `[subpath, index]`, counted as in its `d`. Call screens_inspect_screen for where the layer is (`rect`). To redraw the whole shape, set its `d` with screens_set instead. Ops: `move` {points, dx, dy}; `handle` {point, handle: `in`|`out`, x, y, split?} puts a bezier handle there, and turns the other one with it when the point is smooth unless `split`; `removeHandle` {point, handle}; `insert` {x, y} adds a point to the nearest segment; `delete` {points}; `smooth` {points}; `corner` {points}; `close` {subpath, closed?}.",
            json!({ "screen": screen, "node": node, "edits": { "type": "array", "minItems": 1, "items": { "type": "object", "properties": { "op": { "type": "string", "enum": ["move", "handle", "removeHandle", "insert", "delete", "smooth", "corner", "close"] } }, "required": ["op"] }, "description": "e.g. [{\"op\":\"move\",\"points\":[[0,1]],\"dx\":4,\"dy\":0}]" }, "state": state_edit, "breakpoint": bp_edit, "force": force }),
            &["screen", "node", "edits"],
            false,
        ),
        tool(
            "screens_combine",
            "Combine sibling rects, ellipses and paths into one path: `union` (all of them), `subtract` (the bottom one without the others), `intersect` (where all overlap) or `exclude` (where an odd number do). The bottom layer becomes the result and keeps its id and colors; the others are removed. Changes every layout, as they share layers.",
            json!({ "screen": screen, "nodes": { "type": "array", "items": { "type": "string" }, "minItems": 2, "description": "Ids of layers in the same frame" }, "op": { "type": "string", "enum": ["union", "subtract", "intersect", "exclude"] }, "force": force }),
            &["screen", "nodes", "op"],
            false,
        ),
        tool(
            "screens_convert_to_path",
            "Turn a rect or an ellipse into a path that looks the same, so its points can be edited.",
            json!({ "screen": screen, "node": node, "force": force }),
            &["screen", "node"],
            false,
        ),
        tool(
            "screens_import_svg",
            "Add an SVG, such as an icon, as a frame with a path layer for each shape. Colors that match a design token become references to it. Text, images, gradients, masks and filters are not kept; `warnings` says which it had.",
            json!({
                "screen": screen,
                "svg": { "type": "string", "description": "The SVG file's text" },
                "id": { "type": "string", "description": "Id for the new frame, unique on the screen" },
                "name": { "type": "string" },
                "label": { "type": "string", "description": "What a screen reader says for it. Leave out when it is decorative or its button or link already has a name" },
                "ink": { "type": "string", "description": "Color for `currentColor` and black, usually a token such as `{color.text.primary}`" },
                "parent": { "type": "string", "description": "Id of the frame to insert into, or of an instance whose component has slots; omit for the screen's top level" },
                "slot": slot,
                "index": { "type": "integer", "minimum": 0, "description": "Position among siblings; omit to append" },
                "x": { "type": "number", "description": "Place in the parent; leave out in auto layout" },
                "y": { "type": "number" },
                "breakpoint": { "type": "string", "description": "Show it only from this breakpoint up" },
                "state": { "type": "string", "description": "Show it only in this state. Not together with `breakpoint`" },
                "force": force
            }),
            &["screen", "svg", "id"],
            false,
        ),
        tool(
            "screens_export_svg",
            "A screen, or one layer with everything in it, as SVG text.",
            json!({ "screen": screen, "node": { "type": "string", "description": "Layer to export; omit for the whole screen" }, "breakpoint": bp, "state": state, "modes": modes, "locale": locale }),
            &["screen"],
            true,
        ),
        tool(
            "screens_ungroup",
            "Replace a frame with its children, which keep where they are drawn. Returns the children's ids.",
            json!({ "screen": screen, "node": node, "force": force }),
            &["screen", "node"],
            false,
        ),
        tool(
            "screens_create_component",
            "Turn a layer into a new component (components/<id>.json) and put an instance of it in its place. Position and size stay on the instance; each text inside becomes a string prop defaulting to its current text. Include layers that only some states show, such as an error message, with `visible: false`: layers can't be added later. Then give it its looks, such as hover and disabled, with screens_set_component_state.",
            json!({
                "screen": screen,
                "node": { "type": "string", "description": "The layer to turn into a component" },
                "id": { "type": "string", "description": "Component id and file name: letters, digits, `-` and `_`" },
                "name": { "type": "string" },
                "force": force
            }),
            &["screen", "node", "id", "name"],
            false,
        ),
        tool(
            "screens_set_component_field",
            "Set one field of a layer inside a component, everywhere the component is used, as screens_set does on a screen. Let instances differ by using a prop, such as `a11y.label` as `{props.label}` so a field is read out by its own label. To change one instance, set its `props` with screens_set instead; for a look such as hover, use screens_set_component_state.",
            json!({
                "component": { "type": "string" },
                "node": { "type": "string", "description": "Layer id from screens_get_component" },
                "field": { "type": "string" },
                "value": value,
                "force": force
            }),
            &["component", "node", "field", "value"],
            false,
        ),
        tool(
            "screens_set_component_state",
            "Design how a component looks in a state, everywhere it is used: `hover`, `pressed`, `selected`, `invalid`, `disabled`, `focus`, or another with a `when`. The state is added if needed. Give only what differs from the normal look. States on at once apply in that order, later ones winning; for a look of their own, name them together in that order, such as `invalid+focus`. Every control needs a visible `focus`, such as an `outline`. To show states on a screen, set `states` on an instance with screens_set, such as `[\"invalid\"]`; do that and render it to check the look.",
            json!({
                "component": { "type": "string" },
                "name": { "type": "string", "description": "The state, such as `disabled` or `invalid+focus`" },
                "overrides": { "type": "object", "additionalProperties": { "type": ["object", "null"] }, "description": "The fields that change, by layer id from screens_get_component, nested as in the document: {\"box\": {\"stroke\": \"{color.border.invalid}\", \"outline\": {\"color\": \"{color.border.focus}\", \"width\": 2, \"offset\": 2}}, \"error\": {\"visible\": true}}. A field that is null is removed in this state. A layer given here replaces all this state changed on it, null puts it back to normal, and layers left out stay" },
                "variants": { "type": "object", "description": "What a variant needs instead, on top of `overrides`, by enum prop, value and layer id: {\"variant\": {\"secondary\": {\"box\": {…}}}}" },
                "announce": { "type": ["string", "null"], "description": "What a screen reader announces when the state appears, such as `{props.error}`. null removes it" },
                "when": { "type": ["string", "null"], "description": "What causes it, in a sentence. Needed for a name that is not listed above" },
                "force": force
            }),
            &["component", "name"],
            false,
        ),
        tool(
            "screens_remove_component_state",
            "Remove a state's look from a component.",
            json!({ "component": { "type": "string" }, "name": { "type": "string" }, "force": force }),
            &["component", "name"],
            false,
        ),
        tool(
            "screens_promote_to_token",
            "Turn a layer's raw color or size into a new design token and point the field at it, e.g. a raw `fill` of `#2457f5` becomes `{color.brand.primary}`. The token goes into the token file and group of its nearest neighbors, as a DTCG color (or dimension in px, or number for opacity). At a breakpoint, a value the breakpoint overrides is promoted there; otherwise the base value is. A new color is the same in every mode: give it a dark value with screens_set_token_mode.",
            json!({
                "screen": screen,
                "node": node,
                "field": { "type": "string", "description": "A field holding a raw value, e.g. `fill`, `radius`, `layout.gap`" },
                "token": { "type": "string", "description": "New token path, e.g. `color.brand.primary`; must not exist yet" },
                "state": state_edit, "breakpoint": bp_edit,
                "force": force
            }),
            &["screen", "node", "field", "token"],
            false,
        ),
        tool(
            "screens_set_token_mode",
            "Give a token a value of its own in one mode, such as a lighter red in dark mode. Use it for a new color that fails contrast there, instead of another token for dark. It is saved in that mode's own token file, and every screen that uses the token follows. The token must exist: make one with screens_promote_to_token. Prefer another token as the value, such as `{color.neutral.50}`, when one fits.",
            json!({
                "token": { "type": "string", "description": "The token's path, e.g. `color.border.invalid`" },
                "collection": { "type": "string", "description": "Collection name from screens_project, such as `color-mode`" },
                "mode": { "type": "string", "description": "One of its modes, such as `dark`" },
                "value": { "type": ["string", "number", "boolean", "array", "object", "null"], "description": "A CSS color, a number of points for a size, a `{token}`, or a DTCG value for another type. null goes back to the ordinary value" },
                "force": force
            }),
            &["token", "collection", "mode", "value"],
            false,
        ),
        tool(
            "screens_import_tokens",
            "Import a design system's tokens into the project: a token JSON file (DTCG, or the older format of Style Dictionary and Tokens Studio), a CSS file, or a DTCG document you wrote, such as one converted from Swift, Kotlin or a JavaScript theme. Pass `file`; or `files` with `name` for a design system in several JSON or several CSS files, since they refer to each other; or `document` with `name`. Give JSON files that have the same tokens for the dark theme as `dark`, and they become a mode. Leave out files for other themes, such as high contrast: of two values for a token, the first file's is used. It is saved as `tokens/<name>.tokens.json`, and replaces the whole file if there is one (`replaced`); `changes` lists the tokens that were added, changed and removed, and what still uses a removed one (`usedBy`). Call it with `check` first when the file exists. It is refused when the file was changed since it was imported, or doesn't say it was imported: show the user what would be lost, and pass `overwrite` only if they agree. When you convert, copy values and names exactly and keep aliases. For a value you worked out, add `\"$extensions\": {\"io.github.mikepaggi.screens.source\": {\"inferred\": \"measured in a screenshot\"}}` to the token, saying how; leave out what you can't tell. Give the files you converted on the document's top group, as `\"$extensions\": {\"io.github.mikepaggi.screens.source\": {\"files\": [\"Sources/Theme.swift\"]}}`, never with a full path. Tell the user what was `skipped` and why. When a CSS variable was skipped because it refers to one that is not in the file, look for the file that has it and import both together. Dark values in CSS become a mode too: in the reply, `dark` says which, and which selectors or files they are `from`, for the user to confirm. `keepsDark` lists the tokens whose dark value is still the project's own, as the files give none: tell the user, since it may not suit the new light value. Refused when it adds errors, such as an alias to a token that does not exist or text whose contrast becomes too low. `diagnostics` has the warnings about the file and, with `force`, the errors it added. `used` is false when `screens.json` lists other token files, so these tokens do not exist until it lists this one.",
            json!({
                "file": { "type": "string", "description": "A `.css` or `.json` file: a full path, or one relative to the project folder" },
                "files": { "type": "array", "items": { "type": "string" }, "description": "Several `.json` files, or several `.css` files, to save together" },
                "dark": { "type": "array", "items": { "type": "string" }, "description": "With `file` or `files`, and `name`: the `.json` files with the dark theme's values. Not for CSS, which says itself what is dark" },
                "document": { "type": "object", "description": "DTCG tokens, e.g. {\"color\": {\"ink\": {\"$type\": \"color\", \"$value\": \"#111111\"}}}" },
                "name": { "type": "string", "description": "With `files`, `dark` or `document`: the file's name without an extension, e.g. `acme`. Letters, digits, `-` and `_`" },
                "check": { "type": "boolean", "description": "Write nothing, and only return what would change. Default false" },
                "overwrite": { "type": "boolean", "description": "Replace the file even if that loses changes that are not from an import. Default false" },
                "force": force
            }),
            &[],
            false,
        ),
        tool(
            "screens_set_strings",
            "Add or change strings, or their translations, by id. This changes the text everywhere the string is used. Set the source text first, then translate it with `locale`; send a language's strings together, as each call is one undo step. A translation keeps the source text it was made from, so it is listed as `stale` when that changes. Keep placeholders such as `{name}` as they are.",
            json!({
                "strings": { "type": "object", "additionalProperties": { "type": ["string", "null"] }, "description": "Text by string id, e.g. {\"settings_title\": \"Settings\"}. Ids use letters, digits and `_`. null removes the string, and from the source language its translations too" },
                "locale": { "type": "string", "description": "Language of the text, e.g. `de` or `pt-BR`. A new one gets a file. Omit for the source language" },
                "descriptions": { "type": "object", "additionalProperties": { "type": "string" }, "description": "What each string is for, by id, to help translators. Source language only" },
                "force": force
            }),
            &["strings"],
            false,
        ),
        tool(
            "screens_extract_strings",
            "Turn plain text into strings that can be translated: each text goes into the source language's string file and the layer refers to it. Give a `screen` for its layers, or a `component` for text that belongs to the component, such as the Back of a navigation bar, which changes every screen that uses it; text that only a variant sets is not turned. An id that already has exactly this text is used again. At a breakpoint, text the breakpoint overrides is what is turned; otherwise the base design's is. All of them are one undo step.",
            json!({
                "screen": screen,
                "component": { "type": "string", "description": "Component id, in place of `screen`" },
                "strings": { "type": "array", "minItems": 1, "items": { "type": "object", "properties": {
                    "node": { "type": "string", "description": "The layer with the text, on the screen or in the component" },
                    "prop": { "type": "string", "description": "In place of `node`, with `component` only: the text prop whose default is the text, e.g. `title`" },
                    "field": { "type": "string", "description": "`text` (default), `a11y.label`, `a11y.hint`, or a text prop of an instance such as `props.label`" },
                    "id": { "type": "string", "description": "Id for the string, after what it means, e.g. `settings_title`" }
                }, "required": ["id"], "additionalProperties": false } },
                "breakpoint": { "type": "string", "description": "With `screen` only: breakpoint name from screens_project, for text that differs there" },
                "state": { "type": "string", "description": "With `screen` only: state, for text that differs there. Not together with `breakpoint`" },
                "force": force
            }),
            &["strings"],
            false,
        ),
        tool(
            "screens_comments",
            "Review comments people left on screens, open ones only unless `all`. Each has its screen, id, text, and the layer (`node`) or point it is pinned to. Each may have `replies`, its thread. Act on them, answer with screens_reply_comment, then mark each done with screens_resolve_comment.",
            json!({ "screen": { "type": "string", "description": "Only this screen" }, "all": { "type": "boolean", "description": "Include resolved comments" } }),
            &[],
            true,
        ),
        tool(
            "screens_add_comment",
            "Leave a comment on a screen, on a layer (`node`), at a point (`x`, `y`) or on an area (`x`, `y`, `w`, `h`), e.g. to explain a change or ask a question.",
            json!({
                "screen": screen,
                "text": { "type": "string" },
                "node": { "type": "string" },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "w": { "type": "number", "description": "Area width, with x, y and h" },
                "h": { "type": "number", "description": "Area height" },
                "author": { "type": "string", "description": "Who is writing, e.g. the agent's name" }
            }),
            &["screen", "text"],
            false,
        ),
        tool(
            "screens_reply_comment",
            "Answer in a comment's thread, e.g. to say what you changed or ask a question back.",
            json!({ "screen": screen, "comment": { "type": "string" }, "text": { "type": "string" }, "author": { "type": "string", "description": "Who is writing, e.g. the agent's name" } }),
            &["screen", "comment", "text"],
            false,
        ),
        tool(
            "screens_resolve_comment",
            "Mark a comment done once it has been addressed (or `resolved: false` to reopen it).",
            json!({ "screen": screen, "comment": { "type": "string" }, "resolved": { "type": "boolean" } }),
            &["screen", "comment"],
            false,
        ),
        tool(
            "screens_templates",
            "The templates a new screen can start from: Blank, plus the project's own `templates/*.json`, with each one's id, name, description and size.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "screens_new_screen",
            "Create a screen from a template (default `blank`, one auto layout column) or as a copy of another (`from`), at that one's size or the width and height given. To try ideas or offer options, use `area` `exploration`: production stays as it is and raw values are warnings. Layers sized to the template's full width or height are resized to match.",
            json!({
                "id": { "type": "string", "description": "File name and id: letters, digits, `-` and `_`" },
                "name": { "type": "string" },
                "area": { "type": "string", "enum": ["production", "exploration"], "description": "Default `production`. An `exploration` made `from` a screen records it as the final version, in `explores`." },
                "from": { "type": "string", "description": "Screen id to copy, instead of a template. Its comments and code link are left out." },
                "template": { "type": "string", "description": "Template id from screens_templates" },
                "width": { "type": "number", "exclusiveMinimum": 0 },
                "height": { "type": "number", "exclusiveMinimum": 0 },
                "force": force
            }),
            &["id", "name"],
            false,
        ),
        tool(
            "screens_promote",
            "Make an exploration the production version. Only when the user asks for it: say which one they chose if that is unclear. It replaces the screen it `explores`, which keeps its id, name, code link and comments, or with `asNew` (and when it explores none) becomes a production screen of its own; the exploration's file is removed. Refused while it breaks any production rule, such as a raw value or low contrast in dark mode, and that can't be forced. Call it with `check` first to get what to fix, as `diagnostics`, and whether it is `ready`, without changing anything. If `replacedChanged` is true, the screen it replaces was changed after this copy was made and promoting drops those changes: tell the user and ask first.",
            json!({
                "screen": { "type": "string", "description": "Id of the exploration, from `explorations` in screens_project" },
                "asNew": { "type": "boolean", "description": "Add it beside the screen it explores instead of replacing that one. Default false." },
                "check": { "type": "boolean", "description": "Only report what to fix first. Default false." }
            }),
            &["screen"],
            false,
        ),
        tool(
            "screens_reorder_screen",
            "Move a screen to `index` (0 is first) in the project's screen order, as people see it in the app. Files are not renamed.",
            json!({ "screen": screen, "index": { "type": "integer", "minimum": 0 } }),
            &["screen", "index"],
            false,
        ),
        tool(
            "screens_new_section",
            "Group screens in a new section, such as the steps of a flow, with notes about them. It changes how screens are grouped for people, not the screens or their rules, and can mix production screens and explorations. A screen is in one section at most: one that has a section moves to the new one.",
            json!({
                "name": { "type": "string", "description": "What people call it, such as `Onboarding flow`" },
                "id": { "type": "string", "description": "File name and id: letters, digits, `-` and `_`. Made from the name if left out." },
                "screens": { "type": "array", "items": { "type": "string" }, "description": "Ids of the screens to put in it. They are shown in the project's screen order, not in this one." },
                "columns": columns,
                "notes": notes
            }),
            &["name"],
            false,
        ),
        tool(
            "screens_set_section",
            "Change a section: its name, screens, notes or how many screens are in a row. Only what is given changes. A note on a screen that is removed goes after the screen before it.",
            json!({
                "section": section,
                "name": { "type": "string" },
                "add": { "type": "array", "items": { "type": "string" }, "description": "Ids of screens to put in it, out of any other section" },
                "remove": { "type": "array", "items": { "type": "string" }, "description": "Ids of screens to take out of it. The screens stay in the project." },
                "columns": columns,
                "notes": notes,
                "addNote": {
                    "type": "object",
                    "description": "A note to add without choosing its id, which is in the reply. To change a note, use `notes`.",
                    "properties": {
                        "text": { "type": "string" },
                        "after": { "type": ["string", "null"], "description": "The screen in the section that it follows. Before the first one if left out." }
                    },
                    "required": ["text"],
                    "additionalProperties": false
                }
            }),
            &["section"],
            false,
        ),
        tool(
            "screens_place_screen",
            "Put a screen at a place in a section, or outside all sections, in one edit. It leaves any section it was in, and the project's screen order changes to match. Use this instead of screens_set_section and then screens_reorder_screen. An exploration has no place in the order, so only its section changes.",
            json!({
                "screen": screen,
                "section": { "type": ["string", "null"], "description": "Section id, from `sections` in screens_project. null takes the screen out of its section." },
                "index": { "type": "integer", "minimum": 0, "description": "Its place among the section's other production screens; 0 is first, and a number past the end is last. With `section` null, its place among the screens in no section and the sections, each of which counts as one." }
            }),
            &["screen", "section", "index"],
            false,
        ),
        tool(
            "screens_reorder_section",
            "Move a section: its production screens go together in the project's screen order, the first at `index` (0 is first) among the other screens.",
            json!({ "section": section, "index": { "type": "integer", "minimum": 0 } }),
            &["section", "index"],
            false,
        ),
        tool(
            "screens_remove_section",
            "Delete a section and its notes. Its screens stay in the project.",
            json!({ "section": section }),
            &["section"],
            false,
        ),
        tool(
            "screens_write_screen",
            "Create a new production screen, or replace a screen or exploration, from a full screen document (format, id, name, width, height, fill, children). The rules for nodes in screens_add_node apply.",
            json!({ "document": { "type": "object" }, "force": force }),
            &["document"],
            false,
        ),
        tool(
            "screens_add_breakpoint",
            "Add one of the design system's breakpoints to a screen, or change its frame size. The frame defaults to the breakpoint's minimum width and the base design's height.",
            json!({
                "screen": screen,
                "name": { "type": "string", "description": "Breakpoint name from screens_project" },
                "width": { "type": "number", "exclusiveMinimum": 0 },
                "height": { "type": "number", "exclusiveMinimum": 0 },
                "force": force
            }),
            &["screen", "name"],
            false,
        ),
        tool(
            "screens_remove_breakpoint",
            "Remove a breakpoint and all of its overrides from a screen.",
            json!({ "screen": screen, "name": { "type": "string" }, "force": force }),
            &["screen", "name"],
            false,
        ),
        tool(
            "screens_set_state",
            "Say when a screen shows one of its states and what a screen reader user learns then, or why it never has it. Suggested names are `loading`, `empty`, `error`, `partial` (some content is there), `offline`, `no-permission` and `signed-out`; any other needs a `when`. Fields left out stay as they are, and null removes one. To design how the state looks, pass `state` to screens_set, screens_add_node and screens_remove_node: change only what differs from the normal design. Give every designed state an `announce` or a `focus`.",
            json!({
                "screen": screen,
                "name": { "type": "string", "description": "The state, such as `empty`. Not `default`, which is the normal design" },
                "when": { "type": ["string", "null"], "description": "What causes it, in a sentence, such as `The search worked, and no room is free.`" },
                "announce": { "type": ["string", "null"], "description": "What a screen reader announces when it appears, without moving focus. Use a string such as `{strings.no_rooms}` in a project with `locales`" },
                "focus": { "type": ["string", "null"], "description": "Id of the layer that gets focus when it appears, which can be inside an instance (`retry/label`). It must be there already, so add the state's layers first and set this after. Leave it out when focus stays where it is" },
                "shown": { "type": ["string", "null"], "description": "Id of the screen shown instead, when it looks completely different. Not together with a design of its own" },
                "notNeeded": { "type": ["string", "null"], "description": "Why this screen never has the state. Not together with anything else" },
                "force": force
            }),
            &["screen", "name"],
            false,
        ),
        tool(
            "screens_remove_state",
            "Remove a state from a screen, with how it looks. Layers that only it shows stay, hidden: delete them with screens_remove_node. Refused while `behavior` still leads to it.",
            json!({ "screen": screen, "name": { "type": "string" }, "force": force }),
            &["screen", "name"],
            false,
        ),
        tool(
            "screens_set_behavior",
            "Say what a control on a screen does, for whoever builds it; Screens never runs it. A control has one result, with no conditions. Fields left out stay as they are, and null removes one. `screenNotes` are about the whole screen, such as what scrolls, and need no `node`.",
            json!({
                "screen": screen,
                "node": { "type": "string", "description": "Layer id, which can be inside an instance (`garden/choose`)" },
                "action": { "type": ["string", "null"], "description": "What happens when it is used, in a sentence" },
                "goesTo": { "type": ["string", "null"], "description": "Id of the screen that opens" },
                "shows": { "type": ["string", "null"], "description": "The state this screen changes to, or `default` for its normal design" },
                "rules": { "type": ["array", "null"], "items": { "type": "string" }, "description": "What input is accepted, one rule in each entry. Replaces the list" },
                "notes": { "type": ["string", "null"], "description": "Anything else about this layer, such as what animates" },
                "screenNotes": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Notes about the whole screen. Replaces the list" },
                "force": force
            }),
            &["screen"],
            false,
        ),
        tool(
            "screens_suggest_platform",
            "See what this project's design system needs for another platform, such as when an iPhone app gets a Mac or Android version. Writes nothing. `changes` are the breakpoints to add and a larger smallest touch target, each with an `id`; an empty list means nothing needs to change. `notes` say what stays as it is and why, and `problems` list the controls, by screen, that would then be too small. Show the user all three before you call screens_add_platform. Pass `changes` to see the result with only some of them.",
            platform.clone(),
            &["platform"],
            true,
        ),
        tool(
            "screens_add_platform",
            "Add another platform to this project's design system. Call screens_suggest_platform first, show the user what would change, and do it only once they agree. It adds breakpoints and raises the smallest touch target, never lowers or removes a value the user set, and changes no screen. `applied` is false when there was nothing to change. Afterwards, fix the `problems` it lists, and use screens_add_breakpoint for each screen that needs a layout at a new breakpoint, if the user wants that.",
            platform,
            &["platform"],
            false,
        ),
        tool(
            "screens_check_library",
            "See what using the design system in another folder (a library) would do to this project, or, without `path`, what removing the one it uses would. Writes nothing. `tokens` counts the tokens and `components` lists the components it gains or loses, `replaces` is the library in use now, `overrides` are the library's tokens the project has its own value for, and `problems` are the errors it would add. Show the user before you call screens_attach_library or screens_detach_library.",
            json!({ "path": library_path.clone() }),
            &[],
            true,
        ),
        tool(
            "screens_attach_library",
            "Use the design system in another folder: its tokens, components, images and fonts. It is read where it is and never changed; the project's own token wins over the library's. It replaces the library in use, if any. Call screens_check_library first, and attach only a folder the user named or agreed to. Refused when it adds errors, such as a component id that both have.",
            json!({ "path": library_path, "force": force }),
            &["path"],
            false,
        ),
        tool(
            "screens_detach_library",
            "Stop using the project's library. Its folder is left as it is. Everything that uses its tokens or components breaks, so call screens_check_library without `path` first and show the user the `problems`. Refused when it adds errors; pass force only if the user agrees.",
            json!({ "force": force }),
            &[],
            false,
        ),
    ]
}

impl Server {
    /// Without a project in the folder, the server can only set one up.
    pub fn open(project: &Path) -> Result<Server, String> {
        let mut server = Server {
            root: project.to_owned(),
            owes_instructions: false,
            session: None,
            state_dir: None,
        };
        match server.find_project() {
            // One that isn't in the folder itself must not keep the server from
            // setting up another. The tools that need a project say what is wrong.
            Err(e) if project.join(MANIFEST_FILE).exists() => return Err(e),
            _ => server.owes_instructions = server.session.is_none(),
        }
        Ok(server)
    }

    /// Opens the project in the server's folder, or the only one that belongs
    /// with it, such as one this server created earlier. Says what to do when
    /// there is none, or more than one.
    fn find_project(&mut self) -> Result<(), String> {
        if self.session.is_some() {
            return Ok(());
        }
        match &projects_near(&self.root)[..] {
            [] => Err(format!(
                "There is no Screens project in {}. Call screens_suggest_setup to see what one for the user's app could be, then screens_create_project once the user agrees.",
                self.root.display()
            )),
            [project] => self.open_project(project),
            several => {
                let folders: Vec<_> = several.iter().map(|p| p.display().to_string()).collect();
                Err(format!(
                    "There are several Screens projects for {}: {}. Ask the user which one they mean. This server then has to be started with its folder: `screens mcp -C <folder>`.",
                    self.root.display(),
                    folders.join(", ")
                ))
            }
        }
    }

    fn open_project(&mut self, project: &Path) -> Result<(), String> {
        let mut session =
            Session::open(project).map_err(|e| format!("can't open {}: {e}", project.display()))?;
        session.check_every_language();
        if let Some(dir) = &self.state_dir {
            session.set_state_dir(dir.clone());
        }
        self.session = Some(session);
        Ok(())
    }

    /// Gives a project outside any repository one of its own. Designs can be
    /// edited without git, so this only says why.
    fn prepare_history(&mut self) {
        let Some(session) = &mut self.session else {
            return;
        };
        let prepared = session.handle(&json!({ "cmd": "git_prepare" }));
        if let Some(e) = prepared["error"].as_str() {
            eprintln!("No local history: {e}");
        }
    }

    fn instructions(&self) -> &'static str {
        match self.session {
            Some(_) => INSTRUCTIONS,
            None => SETUP_INSTRUCTIONS,
        }
    }

    /// The tools that work without a project.
    fn set_up(&mut self, cmd: &str, args: &Json) -> Json {
        let Some(mut answers) = args.as_object().cloned() else {
            return error_result("arguments must be an object".into());
        };
        let root = match answers.remove("root") {
            None | Some(Json::Null) => self.root.clone(),
            Some(Json::String(root)) => PathBuf::from(root),
            Some(_) => return error_result("`root` must be a folder's path".into()),
        };
        let mut reply = remote_command(&root, &json!({ "cmd": cmd, "answers": answers }));
        if reply["ok"] != json!(true) {
            let error = reply["error"].as_str().unwrap_or("failed");
            return error_result(match reply["field"].as_str() {
                Some(field) => format!("{field}: {error}"),
                None => error.to_owned(),
            });
        }
        if cmd == "setup_create" {
            let serving = self.session.is_none();
            if serving {
                let folder = PathBuf::from(reply["folder"].as_str().unwrap_or_default());
                if let Err(e) = self.open_project(&folder) {
                    return error_result(e);
                }
                self.prepare_history();
            }
            reply["serving"] = json!(serving);
        }
        success(reply)
    }

    /// Reads app windows' shared state from another folder than the
    /// per-user one (tests).
    pub fn set_state_dir(&mut self, dir: Option<std::path::PathBuf>) {
        if let Some(session) = &mut self.session {
            session.set_state_dir(dir.clone());
        }
        self.state_dir = Some(dir);
    }

    fn server_info() -> Json {
        json!({ "name": "screens", "title": "Screens", "version": env!("CARGO_PKG_VERSION") })
    }

    /// Handles one JSON-RPC message. Returns the response, or `None` for notifications.
    pub fn handle(&mut self, msg: &Json) -> Option<Json> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Json::as_str).unwrap_or_default();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let id = id?; // notifications (initialized, cancelled...) need no reply

        // Modern requests name their version on every call.
        let requested = params
            .get("_meta")
            .and_then(|m| m.get(PROTOCOL_VERSION_KEY))
            .and_then(Json::as_str);
        if let Some(v) = requested
            && !MODERN_VERSIONS.contains(&v)
            && !LEGACY_VERSIONS.contains(&v)
        {
            let supported: Vec<&str> = MODERN_VERSIONS
                .iter()
                .chain(LEGACY_VERSIONS)
                .copied()
                .collect();
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": {
                "code": -32022, "message": "Unsupported protocol version",
                "data": { "supported": supported, "requested": v } } }));
        }

        let result = match method {
            "initialize" => {
                let asked = params
                    .get("protocolVersion")
                    .and_then(Json::as_str)
                    .unwrap_or(LEGACY_VERSIONS[0]);
                let version = if LEGACY_VERSIONS.contains(&asked) {
                    asked
                } else {
                    LEGACY_VERSIONS[0]
                };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": Self::server_info(),
                    "instructions": self.instructions(),
                }))
            }
            "server/discover" => Ok(cacheable(json!({
                "supportedVersions": MODERN_VERSIONS.iter().chain(LEGACY_VERSIONS).collect::<Vec<_>>(),
                "capabilities": { "tools": {} },
                "instructions": self.instructions(),
            }))),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(cacheable(json!({ "tools": tools() }))),
            "tools/call" => {
                let mut reply = self.call_tool(&params);
                if self.owes_instructions && self.session.is_some() && reply["isError"] == false {
                    self.owes_instructions = false;
                    also_instruct(&mut reply);
                }
                Ok(reply)
            }
            other => Err((-32601, format!("Method not found: {other}"))),
        };

        Some(match result {
            Ok(mut r) => {
                if let Some(obj) = r.as_object_mut() {
                    obj.insert("resultType".into(), json!("complete"));
                    obj.insert(
                        "_meta".into(),
                        json!({ "io.modelcontextprotocol/serverInfo": Self::server_info() }),
                    );
                }
                json!({ "jsonrpc": "2.0", "id": id, "result": r })
            }
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
            }
        })
    }

    fn call_tool(&mut self, params: &Json) -> Json {
        let name = params
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or_default();
        let mut args = params.get("arguments").cloned().unwrap_or(json!({}));
        let cmd = match name {
            "screens_suggest_setup" => return self.set_up("setup_suggest", &args),
            "screens_create_project" => return self.set_up("setup_create", &args),
            "screens_project" => "project",
            "screens_selection" => "app_state",
            "screens_get_screen" => "document",
            "screens_inspect_screen" => "screen",
            "screens_get_component" => "component",
            "screens_component_usages" => "component_usages",
            "screens_tokens" => "tokens",
            "screens_strings" => "strings",
            "screens_validate" => "validate",
            "screens_a11y" => "a11y",
            "screens_render" => "render",
            "screens_export" => "export",
            "screens_set" => "set",
            "screens_set_mode" => "set_mode",
            "screens_move" => "move",
            "screens_add_node" => "add_node",
            "screens_remove_node" => "remove_node",
            "screens_reorder_node" => "reorder_node",
            "screens_group" => "group",
            "screens_move_into" => "move_into",
            "screens_add_auto_layout" => "add_auto_layout",
            "screens_edit_path" => "edit_path",
            "screens_combine" => "combine",
            "screens_convert_to_path" => "convert_to_path",
            "screens_import_svg" => "import_svg",
            "screens_export_svg" => "export_svg",
            "screens_ungroup" => "ungroup",
            "screens_templates" => "templates",
            "screens_new_screen" => "new_screen",
            "screens_comments" => "comments",
            "screens_add_comment" => "add_comment",
            "screens_resolve_comment" => "resolve_comment",
            "screens_reply_comment" => "reply_comment",
            "screens_create_component" => "create_component",
            "screens_promote_to_token" => "promote_to_token",
            "screens_set_token_mode" => "set_token_mode",
            "screens_import_tokens" => "import_tokens",
            "screens_set_strings" => "set_strings",
            "screens_extract_strings" => "extract_strings",
            "screens_promote" => "promote",
            "screens_reorder_screen" => "reorder_screen",
            "screens_new_section" => "new_section",
            "screens_set_section" => "set_section",
            "screens_place_screen" => "place_screen",
            "screens_reorder_section" => "reorder_section",
            "screens_remove_section" => "remove_section",
            "screens_write_screen" => "write_screen",
            "screens_add_breakpoint" => "add_breakpoint",
            "screens_remove_breakpoint" => "remove_breakpoint",
            "screens_set_state" => "set_state",
            "screens_remove_state" => "remove_state",
            "screens_set_component_field" => "set_component_field",
            "screens_set_component_state" => "set_component_state",
            "screens_remove_component_state" => "remove_component_state",
            "screens_set_behavior" => "set_behavior",
            "screens_suggest_platform" => "plan_platform",
            "screens_add_platform" => "add_platform",
            "screens_check_library" => "plan_library",
            "screens_attach_library" => "attach_library",
            "screens_detach_library" => "detach_library",
            other => return error_result(format!("Unknown tool `{other}`")),
        };
        let Some(obj) = args.as_object_mut() else {
            return error_result("arguments must be an object".into());
        };
        if matches!(cmd, "set" | "set_component_field" | "set_token_mode")
            && obj.get("force") != Some(&json!(true))
        {
            unquote(obj);
        }
        obj.insert("cmd".into(), json!(cmd));
        obj.insert("keepStrings".into(), json!(true));
        obj.insert("repository".into(), json!(true));
        let part = match cmd {
            "screen" | "document" => match Part::from_request(&args) {
                Ok(part) => Some(part),
                Err(e) => return error_result(e),
            },
            _ => None,
        };
        let details = match args.get("details").filter(|_| cmd == "tokens") {
            None | Some(Json::Null) => false,
            Some(Json::Bool(details)) => *details,
            Some(_) => return error_result("`details` must be true or false".into()),
        };
        // It may have been made since, such as in the app.
        if let Err(e) = self.find_project() {
            return error_result(e);
        }
        let Some(session) = &mut self.session else {
            return error_result("no project is open".into());
        };
        // Pick up edits made by people, git or other agents since the last call.
        session.handle(&json!({ "cmd": "reload_if_changed" }));
        let mut reply = session.handle(&args);

        if reply.get("ok") != Some(&json!(true)) {
            let msg = reply
                .get("error")
                .and_then(Json::as_str)
                .unwrap_or("failed")
                .to_owned();
            return error_result(msg);
        }
        if cmd == "document" {
            // Include the current problems so the agent sees them with the source.
            let checks = session.handle(&json!({ "cmd": "validate" }));
            let file = reply
                .get("file")
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned();
            let diags: Vec<Json> = checks["diagnostics"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|d| d["file"] == json!(file))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            reply["diagnostics"] = json!(diags);
        }
        if cmd == "render" {
            let data = reply["png"].as_str().unwrap_or_default().to_owned();
            let mut content =
                vec![json!({ "type": "image", "data": data, "mimeType": "image/png" })];
            if let Some(problems) = reply.get("textProblems") {
                let text = json!({ "textProblems": problems }).to_string();
                content.push(json!({ "type": "text", "text": text }));
            }
            return json!({ "content": content, "isError": false });
        }
        if let Some(part) = part
            && let Err(e) = part.keep(&mut reply)
        {
            return error_result(e);
        }
        if cmd == "document"
            && let Some(source) = session.project.strings.source()
        {
            let mut used = serde_json::Map::new();
            strings_in(&reply["document"], source, &mut used);
            if !used.is_empty() {
                reply["strings"] = Json::Object(used);
            }
        }
        if cmd == "screen" {
            trim_inspect(&mut reply);
        }
        if cmd == "tokens" && !details {
            trim_tokens(&mut reply);
        }
        if cmd == "import_tokens" {
            trim_import(&mut reply);
        }
        success(reply)
    }
}

/// A large file can have thousands of declarations that can't be imported, most
/// for the same few reasons, and as many tokens that change.
fn trim_import(reply: &mut Json) {
    trim_list(reply, "skipped");
    trim_list(reply, "keepsDark");
    if let Some(changes) = reply.get_mut("changes").filter(|c| c.is_object()) {
        // Those in use matter most.
        if let Some(removed) = changes["removed"].as_array_mut() {
            removed.sort_by_key(|r| r.get("usedBy").is_none());
        }
        for list in ["added", "changed", "removed"] {
            trim_list(changes, list);
        }
    }
}

/// Keeps the first of a list, and says how many `more` there are.
fn trim_list(reply: &mut Json, key: &str) {
    const MOST: usize = 50;
    let Some(list) = reply.get_mut(key).and_then(Json::as_array_mut) else {
        return;
    };
    let more = list.len().saturating_sub(MOST);
    list.truncate(MOST);
    if more > 0 {
        reply[format!("{key}More")] = json!(more);
    }
}

fn success(mut reply: Json) -> Json {
    if let Some(o) = reply.as_object_mut() {
        o.remove("ok");
    }
    json!({
        "content": [{ "type": "text", "text": reply.to_string() }],
        "structuredContent": reply,
        "isError": false,
    })
}

/// Tells an agent how to work with a project, when there was none to work with as
/// it connected. Some clients show only one of the two kinds of content.
fn also_instruct(reply: &mut Json) {
    if let Some(content) = reply["content"].as_array_mut() {
        content.push(json!({ "type": "text", "text": INSTRUCTIONS }));
    }
    if let Some(structured) = reply["structuredContent"].as_object_mut() {
        structured.insert("instructions".into(), json!(INSTRUCTIONS));
    }
}

/// Adds the caching hints that 2026-07-28 requires on `server/discover` and list
/// results; strict clients such as Codex refuse to connect without them. The
/// reply is the same for everyone, but goes stale at once, so that updating
/// Screens never leaves a client with the old tools.
fn cacheable(mut result: Json) -> Json {
    result["ttlMs"] = json!(0);
    result["cacheScope"] = json!("public");
    result
}

/// Collects the source text of every string a document refers to.
fn strings_in(doc: &Json, source: &StringFile, out: &mut serde_json::Map<String, Json>) {
    match doc {
        Json::String(text) => out.extend(
            string_ids(text).filter_map(|id| Some((id.to_owned(), json!(source.texts.get(id)?)))),
        ),
        Json::Array(all) => all.iter().for_each(|v| strings_in(v, source, out)),
        Json::Object(all) => all.values().for_each(|v| strings_in(v, source, out)),
        _ => {}
    }
}

/// Shortens the `screen` command's reply for agents, who pay for every field.
/// The Mac app needs the full one, so this is done here.
fn trim_inspect(reply: &mut Json) {
    let base = reply["breakpoint"].is_null() && reply["state"].is_null();
    if let Some(o) = reply.as_object_mut() {
        o.retain(|key, value| match key.as_str() {
            // The same as screens_a11y.
            "readingOrder" => false,
            // At the base design, the same as screens_get_screen. At a
            // breakpoint or in a state it has the overrides applied, which no other tool shows.
            "document" => !base,
            "breakpoint" | "state" | "overrides" | "textProblems" => !is_empty(value),
            _ => true,
        });
    }
    if let Some(layers) = reply["screen"]["children"].as_array_mut() {
        layers.iter_mut().for_each(trim_layer);
    }
}

/// Leaves out a resolved layer's fields that are empty or at their default.
/// The description of `screens_inspect_screen` tells agents the defaults.
fn trim_layer(layer: &mut Json) {
    let Some(o) = layer.as_object_mut() else {
        return;
    };
    o.retain(|key, value| match key.as_str() {
        "opacity" => value.as_f64() != Some(1.0),
        "radius" => value.as_f64() != Some(0.0),
        "clip" => value != &json!(false),
        _ => !is_empty(value),
    });
    if let Some(children) = o.get_mut("children").and_then(Json::as_array_mut) {
        children.iter_mut().for_each(trim_layer);
    }
}

/// Shortens the `tokens` command's reply for agents, who use tokens by name.
/// `fields` stays when it is empty: that says not to use the token directly.
fn trim_tokens(reply: &mut Json) {
    let tokens = reply["tokens"].as_array_mut().into_iter().flatten();
    for token in tokens.filter_map(Json::as_object_mut) {
        let in_srgb = token
            .get("color")
            .is_none_or(|c| c["inSrgb"] != json!(false));
        // `fields` already says what `scopes` allow.
        token.retain(|key, _| key != "color" && key != "scopes");
        if !in_srgb {
            token.insert("inSrgb".into(), json!(false));
        }
    }
}

fn is_empty(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::Array(a) => a.is_empty(),
        Json::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn error_result(message: String) -> Json {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

/// Serves newline-delimited JSON-RPC on stdin/stdout until stdin closes.
pub fn run_stdio(project: &Path) -> Result<(), String> {
    let mut server = Server::open(project)?;
    match server.session {
        Some(_) => server.prepare_history(),
        None => eprintln!(
            "No project to open for {}: only the tools that set one up will work",
            project.display()
        ),
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Json>(&line) {
            Ok(Json::Array(batch)) => {
                let replies: Vec<Json> = batch.iter().filter_map(|m| server.handle(m)).collect();
                (!replies.is_empty()).then(|| Json::Array(replies))
            }
            Ok(msg) => server.handle(&msg),
            Err(e) => Some(
                json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("Parse error: {e}") } }),
            ),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
