# Screens MCP server

`screens mcp -C <project>` runs a [Model Context Protocol](https://modelcontextprotocol.io)
server over stdio for one Screens project. It uses the same core and the same
commands as the Mac app, so an agent's edit is checked exactly like a
designer's, and an open canvas shows it within half a second.

It speaks both protocol eras: the `initialize` handshake (2024-11-05 through
2025-11-25) and the stateless 2026-07-28 protocol with `server/discover`.

## Without a project

Started in a folder with no `screens.json`, such as an app's, the server can set
a project up. `screens_suggest_setup` looks for apps
([these](cli.md#init-dir---name-name---from-folder)) and tokens and suggests a
project, and `screens_create_project` makes it once the person agrees. The other
tools say so until then, and work on the new project right after. A project made
for that folder some other way is picked up too. The first reply once there is a
project has the server's `instructions` for working with one, since the agent got
only those for setup when it connected.

The next time, the server can be started in the same folder. With no
`screens.json` in it, it opens the project directly inside it, or at the top of the
git repository around it, where new projects go. Without one there, it looks
deeper inside the folder. When it finds several, the tools list them, and the
server has to be started with the folder of the one you want.

## Connect a client

Install the CLI first: `cargo install --path crates/screens-cli` (puts `screens` on your PATH).
In the Mac app, File > Connect an Agent then shows any of the setups below for the
open project, ready to copy.

`screens mcp setup` prints any of the setups below with your project's path filled
in. `--team` prints the one a team can commit:

```sh
screens mcp setup                                  # lists the agents it knows
screens mcp setup codex -C design/my-app.screens
screens mcp setup vscode --team -C design/my-app.screens
```

For the setups below that are JSON in a file, `--write` adds Screens to that file for
you, after showing the change and asking. It keeps everything else in the file, and
never adds a setting that skips an agent's approval:

```sh
screens mcp setup vscode --write -C design/my-app.screens
```

See [`mcp setup`](cli.md#mcp-setup-agent---team---write---yes). To do it by hand, replace the
example path with your own.

**Claude Code**

```sh
claude mcp add screens -- screens mcp -C /path/to/project.screens
```

This adds the server only for the folder you run it in. For every folder, put
`--scope user` after `add`.

**Codex**

```sh
codex mcp add screens -- screens mcp -C /path/to/project.screens
```

This adds the server to `~/.codex/config.toml`. [Using Codex](#using-codex) has
what to expect.

**Cursor, now Grok Build**

For the desktop app, add this to `~/.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "screens": {
      "type": "stdio",
      "command": "screens",
      "args": ["mcp", "-C", "/path/to/project.screens"]
    }
  }
}
```

For the `grok` command:

```sh
grok mcp add screens -- screens mcp -C /path/to/project.screens
```

[Using Cursor or Grok Build](#using-cursor-or-grok-build) has what to expect.

**VS Code and GitHub Copilot**

For one repository, add a `.mcp.json` at its root. The path can be relative to it:

```json
{
  "mcpServers": {
    "screens": {
      "type": "stdio",
      "command": "screens",
      "args": ["mcp", "-C", "design/my-app.screens"]
    }
  }
}
```

For every folder, add the server to `~/.copilot/mcp-config.json`, which both read.
The JSON is the same as for [Cursor](#connect-a-client) above. If you have the
`copilot` command, it can do that:

```sh
copilot mcp add screens -- screens mcp -C /path/to/project.screens
```

[Using VS Code or GitHub Copilot](#using-vs-code-or-github-copilot) has what to
expect.

**Antigravity CLI and Gemini CLI**

Google moved individual users from Gemini CLI to the Antigravity CLI (`agy`) in
June 2026. Gemini CLI is now for companies with Gemini Code Assist, and for paid
API keys.

```sh
agy mcp add screens -- screens mcp -C /path/to/project.screens           # Antigravity CLI
gemini mcp add -s user screens screens mcp -C /path/to/project.screens   # Gemini CLI
```

A team can commit this instead, as `.agents/mcp_config.json` for Antigravity CLI or
`.gemini/settings.json` for Gemini CLI. The path can be relative to the repository:

```json
{
  "mcpServers": {
    "screens": {
      "command": "screens",
      "args": ["mcp", "-C", "design/my-app.screens"]
    }
  }
}
```

[Using Antigravity CLI or Gemini CLI](#using-antigravity-cli-or-gemini-cli) has
what to expect.

**Claude Desktop and other JSON-configured clients**

```json
{
  "mcpServers": {
    "screens": {
      "command": "screens",
      "args": ["mcp", "-C", "/path/to/project.screens"]
    }
  }
}
```

Agents that cannot use MCP can call the same operations through the CLI with
`--json` (`screens inspect`, `screens validate`, `screens a11y`, `screens render`,
`screens export`).

### Using Codex

Checked with Codex CLI 0.180.0 on macOS on 2026-12-23, with a scripted stand-in
for the model: this shows what Codex sends a model, not how well a model uses it.
Earlier Screens builds don't work with this version: Codex refuses to connect
and the model sees no Screens tools.

- **Edits need approval.** Reading and rendering run without asking. Codex asks
  before each edit, and `codex exec`, which can't ask, cancels it. To allow every
  Screens tool without asking, deletions included, add this to
  `~/.codex/config.toml`:

  ```toml
  [mcp_servers.screens]
  command = "screens"
  args = ["mcp", "-C", "/path/to/project.screens"]
  default_tools_approval_mode = "approve"
  ```

  Screens still validates every edit, and rejects one that adds errors.
- **The model has to search for the tools.** Codex keeps them, and the server's
  instructions, behind its own tool search. If it starts editing the JSON files
  directly, say "use the Screens tools".
- **Long replies lose their middle.** Codex cut replies to about 48,000
  characters. For a large screen, ask for [part of it](#reading-part-of-a-screen).
- **Replies come from `structuredContent`.** Codex passes that to the model and
  leaves out the text in `content`. Images and errors arrive from `content`.

### Using Cursor or Grok Build

Cursor's desktop app is now called Grok Build. It still reads Cursor's config
files, and so does its new command line tool, `grok`. Checked on macOS on
2026-12-23:

- **`grok` 2.0.25**, with a scripted stand-in for the model: this shows what
  `grok` sends a model, not how well a model uses it.
- **The desktop app 3.35.11**, without signing in: it connects and lists every
  tool. Its agent needs an account, so we haven't tested it making edits.

We haven't tested the older `cursor-agent` command or earlier versions of Cursor.

What to expect:

- **A project's own config needs your OK.** `grok` starts a server from a
  project's `.cursor/mcp.json` only once you trust the folder (`grok --trust`).
  The desktop app found one there but didn't start it by itself; the one in
  `~/.cursor/mcp.json` started right away.
- **Without a person to ask, `grok -p` stops at the first Screens call**, even
  one that only reads. To allow the Screens tools and nothing else, deletions
  included:

  ```sh
  grok -p "Add a sign out button to the home screen" --allow 'MCPTool(screens__*)'
  ```

  Screens still validates every edit, and rejects one that adds errors.
- **Long replies go to a file.** `grok` gives the model the file's path instead.
  For a large screen, ask for [part of it](#reading-part-of-a-screen).
- **Replies come from `content`.** `grok` passes on the text and leaves out
  `structuredContent`. Images arrive too.

### Using VS Code or GitHub Copilot

VS Code's agent runs on GitHub Copilot, which is also the `copilot` command.
Checked on macOS on 2026-12-23 with VS Code 1.151.1 and Copilot CLI 1.0.129, with
a scripted stand-in for the model and no sign-in: this shows what they send a
model, not how well a model uses it. We haven't tested GitHub's own models or
earlier versions.

- **Every call needs your OK**, even one that only reads. In VS Code, the arrow
  next to **Allow Once** has longer-lasting choices. `copilot -p` can't ask, so it
  refuses the call. To allow the Screens tools and nothing else, deletions
  included:

  ```sh
  copilot -p "Add a sign out button to the home screen" --allow-tool=screens
  ```

  Screens still validates every edit, and rejects one that adds errors.
- **A repository's `.mcp.json` needs a trusted folder.** `copilot -p` skips it, with
  a warning, until you trust the folder in `copilot`.
- **`.vscode/mcp.json` still works in VS Code**, but VS Code now offers to migrate
  it, and the `copilot` command doesn't read it.
- **The model doesn't get the server's instructions.** The main rules are in the
  tool descriptions too. To send the instructions as well, start `copilot` with
  `--allow-all-mcp-server-instructions`, which does so for every server.
- **In VS Code, the model has to search for the tools.** If it starts editing the
  JSON files directly, say "use the Screens tools".
- **Long replies go to a file.** The model gets the first 500 characters and the
  file's path. For a large screen, ask for [part of it](#reading-part-of-a-screen).
- **With your own model, images need turning on:** set `vision` for it in VS Code,
  or `COPILOT_PROVIDER_VISION=true` for `copilot`.

### Using Antigravity CLI or Gemini CLI

Checked on macOS on 2026-12-23 with Antigravity CLI 1.6.1 and Gemini CLI 0.74.1,
with a scripted stand-in for the model and no sign-in: this shows what they send
a model, not how well a model uses it. We haven't tested the Antigravity desktop
app. Google's docs say it shares `~/.gemini/config/mcp_config.json` with `agy`.

Antigravity CLI:

- **Every call needs your OK**, even one that only reads. `agy -p` can't ask, so it
  refuses the call. To allow the Screens tools and nothing else for one run,
  deletions included:

  ```sh
  agy --settings '{"permissions":{"allow":["mcp(screens/*)"]}}' -p "Add a sign out button to the home screen"
  ```

  Screens still validates every edit, and rejects one that adds errors.
- **A team can commit the setup** as `.agents/mcp_config.json`, from
  [Connect a client](#connect-a-client).
- **The model sees only the tools' names at first.** It has to open files for their
  descriptions and the server's instructions. If it starts editing the JSON files
  directly, say "use the Screens tools".
- **Images and long replies go to a file**, and the model gets the file's path. For
  a large screen, ask for [part of it](#reading-part-of-a-screen).

Gemini CLI:

- **It starts no servers in an untrusted folder**, not even your own. Trust the
  folder first, or start with `--skip-trust`.
- **`gemini -p` hides the Screens tools**, because it can't ask for approval. Add
  `--trust` to `gemini mcp add` to allow them without asking, deletions included.
  This then applies to every session, not only `-p`.
- **A team can commit the setup** as `.gemini/settings.json`, from
  [Connect a client](#connect-a-client). It loads once each person
  trusts the folder, but not with `--skip-trust`. Don't commit `"trust": true`: it
  would skip approval for everyone.
- **Long replies lose their middle.** The model gets the first 8,000 and last 32,000
  characters, and the path of a file with the rest.

## Tools

| Tool | Parameters | What it does |
| --- | --- | --- |
| `screens_suggest_setup` | `root`?, `name`?, `folder`?, `apps`?, `platforms`?, `tokens`?, `tokenFiles`?, `start`?, `linkCode`? | What was `found` in an app's folder, and the project suggested for it. Writes nothing. See [Without a project](#without-a-project). |
| `screens_create_project` | the same | Create that project. Refused when one is already in its folder. `serving` says whether the other tools now work on it; a server that already had a project keeps that one. |
| `screens_project` | none | Breakpoints, the `designSystem` with its token files and the read-only `library` it comes from, token collections and their modes, languages (`locales`), screens (and the breakpoints each uses), `explorations`, `sections` with their screens and notes, components (typed props, slots, code bindings), and the git `repository` the project uses. Start here. |
| `screens_selection` | none | What is open in the Screens app: the screen, the breakpoint, the [state](#states-and-behavior) (`state`, null for the normal design) and the selected layers, each with its frame after auto layout (in the design's default modes, whatever modes the app shows), its parent and its stored JSON at that breakpoint. `running: false` when the app has no window on the project. See [The app's selection](#the-apps-selection). |
| `screens_get_screen` | `screen`, `node`?, `depth`? | The stored JSON of a screen, with its [states and behavior](#states-and-behavior), or [part of it](#reading-part-of-a-screen), plus its current diagnostics, and the source text of the `strings` it refers to. |
| `screens_inspect_screen` | `screen`, `node`?, `depth`?, `breakpoint`?, `state`?, `modes`?, `locale`? | The screen, or [part of it](#reading-part-of-a-screen), resolved: absolute frames after auto layout, token values, expanded instances. See [Inspect replies](#inspect-replies). |
| `screens_get_component` | `component` | A component's full document. With [states](../spec/format-v0.md#component-states), `stateOrder` lists them in the order they apply; later ones win. |
| `screens_component_usages` | `component` | Every screen, component and template that uses a component, and the layers that place it. The same reply as [`screens usages --json`](cli.md#usages-component), which describes it. |
| `screens_tokens` | `modes`?, `field`?, `details`? | Every token with its resolved value, the `fields` it is meant for (empty when it is not for direct use), and the modes that change it. With `field`, only the tokens meant for that field. Colors are hex, with `inSrgb: false` when that is only the nearest color. A `file` token (an image) has its path, and its accessible name as `label`. With `details`, also each color in OKLCH, Display P3 and HSL, and the token's `scopes`. |
| `screens_strings` | `locale`?, `todo`? | Every [string](../spec/format-v0.md#strings-stringslanguagearb) by id, with its source text, description and how many places use it (`uses`). With `locale`, its translation and what is left to do: `untranslated`, or `stale` when the source text changed since. With `todo`, only those. |
| `screens_validate` | none | Whole-project check: format, tokens, components, code links, accessibility, and text that does not fit, in every language. A problem only in a translation has its `locale`. |
| `screens_a11y` | `screen`, `breakpoint`?, `state`?, `modes`?, `locale`? | What VoiceOver announces, in order, and accessibility problems. In a `state`, `arrival` is what is announced and where focus goes when it appears. |
| `screens_render` | `screen`, `breakpoint`?, `state`?, `modes`?, `locale`?, `textScale`? (0.5 to 4, default 1), `scale`? (0.25 to 3, default 1) | The screen as a PNG image. `textScale` 2 shows all text at 200%, as [`screens render`](cli.md#render-screen--b-breakpoint---state-state--m-collectionmode--l-language---text-scale-n--o-file---scale-n) describes, and adds `textProblems` as text: what doesn't fit then. |
| `screens_export` | `screens`?, `dir`?, `scale`? (default 2), `breakpoints`? (default true), `state`?, `allStates`? (default false), `modes`?, `allModes`? (default false), `locale`?, `allLocales`? (default false), `textScale`?, `addTextScales`?, `a11y`? | Write PNGs of each screen and its breakpoints, plus `index.json`, into `dir` (default `screenshots` in the project). `allStates` adds each state a screen has a design for. `modes` shows every image in those modes; `allModes` adds an image for each other mode, one collection at a time. `locale` and `allLocales` do the same for languages. `textScale` shows larger text in every image, and `addTextScales`, such as `[2]`, adds an image at each scale. With `a11y`, also reading-order annotated images and Markdown notes. Same as [`screens export`](cli.md#export-screen--o-dir---scale-n---base-only---state-state----all-states--m-collectionmode---all-modes--l-language----all-locales---text-scale-n---add-text-scale-n---a11y), which has the file names. |
| `screens_set` | `screen`, `node`, `field`, `value`, `breakpoint`?, `state`?, `force`? | Set one node field (`text`, `fill`, `layout.gap`, `layout.wrap`, `a11y.label`...). `null` removes it. With `breakpoint`, `childOrder` takes a frame's child ids in the order to use there. Refuses plain text over a string such as `{strings.title}`, unless forced. |
| `screens_set_mode` | `screen`, `collection`, `mode`, `node`?, `breakpoint`?, `state`?, `force`? | Save the mode a screen uses, or a frame or instance (`node`) and everything in it. `mode: null` inherits again. |
| `screens_move` | `screen`, `node`, `dx`, `dy`, `breakpoint`?, `state`?, `force`? | Move a node by dx/dy (not for nodes placed by auto layout). |
| `screens_add_node` | `screen`, `node`, `parent`?, `slot`?, `index`?, `breakpoint`?, `state`?, `force`? | Insert a node tree into a frame, the screen, or a [slot](../spec/format-v0.md#slots) of an instance (`parent` is the instance; `slot` can be left out when there is one). In a slot, `index` counts the layers in it. |
| `screens_remove_node` | `screen`, `node`, `breakpoint`?, `state`?, `force`? | Delete a node and its children. With `breakpoint` or `state`, hide it there instead. |
| `screens_reorder_node` | `screen`, `node`, `index`, `breakpoint`?, `state`?, `force`? | Move a node among its siblings (draw order, auto layout order, reading order). With `breakpoint`, only from there up; `index: null` then goes back to the narrower layouts' order. |
| `screens_group` | `screen`, `nodes`, `id`, `direction`?, `force`? | Wrap sibling nodes in a new frame that hugs them; with `direction`, an auto layout stack that places them. |
| `screens_move_into` | `screen`, `node`, `parent`, `slot`?, `index`?, `breakpoint`?, `force`? | Move a node into another frame, into a slot of an instance as `screens_add_node` does, or to the top level (`parent: null`). Auto layout places it there; anywhere else it keeps where it is drawn. Moves it in every layout; `breakpoint` only says which order `index` is in. |
| `screens_add_auto_layout` | `screen`, `node`, `direction`?, `breakpoint`?, `state`?, `force`? | Make a frame an auto layout stack that hugs its layers. |
| `screens_edit_path` | `screen`, `node`, `edits`, `breakpoint`?, `state`?, `force`? | Move, add, delete, smooth or sharpen a path's points and handles. |
| `screens_combine` | `screen`, `nodes`, `op`, `force`? | Combine sibling shapes into one path: `union`, `subtract`, `intersect` or `exclude`. |
| `screens_convert_to_path` | `screen`, `node`, `force`? | Turn a rect or an ellipse into a path. |
| `screens_import_svg` | `screen`, `svg`, `id`, `name`?, `label`?, `ink`?, `parent`?, `slot`?, `index`?, `x`?, `y`?, `breakpoint`?, `state`?, `force`? | Add an SVG as a frame of path layers, with colors that match a token as references to it. |
| `screens_export_svg` | `screen`, `node`?, `breakpoint`?, `state`?, `modes`?, `locale`? | A screen or one layer as SVG text. |
| `screens_ungroup` | `screen`, `node`, `force`? | Replace a frame with its children, keeping where they are drawn. |
| `screens_templates` | | The templates a new screen can start from: Blank plus the project's `templates/*.json`. |
| `screens_new_screen` | `id`, `name`, `area`?, `from`?, `template`?, `width`?, `height`?, `force`? | Create a screen from a template, or as a copy of the screen `from`. With `area` `exploration` it is an idea to try, and production stays as it is. See [Which screen is final](#which-screen-is-final). |
| `screens_promote` | `screen`, `asNew`?, `check`? | Make an exploration the production version, in place of the screen it explores or as a new one. Refused until it passes every production rule, with no `force`. `check` only lists what to fix, and says with `replacedChanged` when the screen it replaces was changed since the copy was made. |
| `screens_comments` | `screen`?, `all`? | Open review comments, with the layer or point each is pinned to. |
| `screens_add_comment` | `screen`, `text`, `node`?, `x`?, `y`?, `w`?, `h`?, `author`? | Leave a comment on a layer, at a point, or on an area. |
| `screens_reply_comment` | `screen`, `comment`, `text`, `author`? | Answer in a comment's thread. |
| `screens_resolve_comment` | `screen`, `comment`, `resolved`? | Mark a comment done (or reopen it). |
| `screens_create_component` | `screen`, `node`, `id`, `name`, `force`? | Turn a layer into a new component and put an instance in its place; texts become props, and an accessible name that repeats one follows its prop. |
| `screens_set_component_field` | `component`, `node`, `field`, `value`, `force`? | Set one field of a component's layer, everywhere it is used, such as `a11y.label` as `{props.label}`. Plain text over a prop or a string is refused. |
| `screens_set_component_state` | `component`, `name`, `overrides`?, `variants`?, `announce`?, `when`?, `force`? | Design how a component looks in a [state](../spec/format-v0.md#component-states), such as `hover` or `invalid+focus`. A layer in `overrides` replaces what the state changed on it, or with `null` goes back to normal; layers and fields left out stay. Checked against the whole project. |
| `screens_remove_component_state` | `component`, `name`, `force`? | Remove a state's look from a component. |
| `screens_write_screen` | `document`, `force`? | Create or replace a whole screen from its document. |
| `screens_promote_to_token` | `screen`, `node`, `field`, `token`, `breakpoint`?, `state`?, `force`? | Turn a raw color or size into a new design token and use it in the field. The token joins the file and group of its nearest neighbors, in the project's own files: a library is read-only. |
| `screens_set_token_mode` | `token`, `collection`, `mode`, `value`, `force`? | Give a token a value of its own in one mode, such as dark, in that mode's token file. `null` goes back to the ordinary value. Checked against the whole project. |
| `screens_import_tokens` | `file`, `files` and `name`, or `document` and `name`; `dark`?, `check`?, `overwrite`?, `force`? | Import a token JSON file (DTCG, or Style Dictionary's older format) or a CSS file, several JSON or several CSS files of one design system together, or a DTCG document the agent wrote, as `tokens/<name>.tokens.json`, with the JSON files of the `dark` theme as a mode, replacing one with that name. Replies with the `file`, how many `tokens`, what was `skipped` and why (the first 50, then `skippedMore`), whether it was `replaced` and the `changes` that made (up to 50 tokens `added`, `changed` and `removed` each), the `dark` values it made a mode of and which selectors or files they are `from`, the tokens whose dark value is still the project's own (`keepsDark`, up to 50), the resolver file it was `listedIn`, whether it is `used`, and `diagnostics`. Does what [`tokens import`](cli.md#tokens-import-file---dark-file---name-name---check----overwrite) does, and is put back if it adds errors. `check` writes nothing. Without `overwrite`, it is refused when the file has changes that are not from an import. See [Bringing in a design system's tokens](importing-tokens.md). |
| `screens_set_strings` | `strings`, `locale`?, `descriptions`?, `force`? | Set the text of strings by id, in the source language or as translations in `locale`, which gets a file if it has none. `null` removes one. |
| `screens_extract_strings` | `screen` or `component`, `strings`, `breakpoint`?, `state`?, `force`? | Turn plain text in layers (`node`, `field`?, `id` each) into strings of the source language. With `component`, it is the component's own text, on every screen that uses it, and an entry can have `prop` in place of `node` for the default of a text prop. Text that only a variant sets is not turned. |
| `screens_reorder_screen` | `screen`, `index` | Move a screen in the project's screen order (`screens` in screens.json). |
| `screens_new_section` | `name`, `id`?, `screens`?, `columns`?, `notes`? | Group screens in a new section, with notes. See [Sections](#sections). |
| `screens_set_section` | `section`, `name`?, `add`?, `remove`?, `columns`?, `notes`?, `addNote`? | Change a section's name, screens, screens in a row or notes. Only what is given changes. `addNote` (`text`, `after`?) adds a note and picks its id. |
| `screens_place_screen` | `screen`, `section`, `index` | Put a screen at a place in a section, or outside all sections when `section` is null, as one edit. |
| `screens_reorder_section` | `section`, `index` | Move a section, by moving its production screens together in the screen order. |
| `screens_remove_section` | `section` | Delete a section and its notes. Its screens stay. |
| `screens_add_breakpoint` | `screen`, `name`, `width`?, `height`?, `force`? | Add one of the design system's breakpoints to a screen, or change its frame size. |
| `screens_remove_breakpoint` | `screen`, `name`, `force`? | Remove a breakpoint and its overrides from a screen. |
| `screens_set_state` | `screen`, `name`, `when`?, `announce`?, `focus`?, `shown`?, `notNeeded`?, `force`? | Say when a [state](#states-and-behavior) happens and what a screen reader user learns then, that another screen is `shown`, or why it is not needed. Adds the state if needed; `null` removes a field. |
| `screens_remove_state` | `screen`, `name`, `force`? | Remove a state and its overrides. Layers only it shows stay, hidden. |
| `screens_set_behavior` | `screen`, `node`?, `action`?, `goesTo`?, `shows`?, `rules`?, `notes`?, `screenNotes`?, `force`? | Say what a control does, or with `screenNotes` how the whole screen behaves. `null` removes a field. |
| `screens_suggest_platform` | `platform`, `changes`? | What the design system needs for another platform: `changes` (breakpoints to add, a larger smallest touch target), `notes` on what stays, and the new `problems` by screen. Writes nothing. See [`add-platform`](cli.md#add-platform-platform---check---only-change). |
| `screens_add_platform` | the same | Make those changes, or only the `changes` named by `id`. Changes no screen. |
| `screens_check_library` | `path`? | What using the design system in the folder `path` would do, or, without it, what detaching the one in use would: `tokens`, `components`, `overrides` and new `problems`. Writes nothing. See [`library attach`](cli.md#library-attach-folder---check----force). |
| `screens_attach_library` | `path`, `force`? | Use that folder's tokens, components, images and fonts. They stay read-only. |
| `screens_detach_library` | `force`? | Stop using it. Refused while anything uses its tokens or components, unless forced. |

Parameters marked `?` are optional. The read tools (`screens_suggest_setup`,
`screens_suggest_platform`, `screens_check_library`, those from `screens_project` to `screens_render`, and `screens_export_svg`) are
marked `readOnlyHint`; `screens_remove_node`, `screens_remove_breakpoint`, `screens_remove_state`,
`screens_remove_section`, `screens_detach_library` and `screens_promote` are marked `destructiveHint`. The full input schemas come from `tools/list`, or
from `tools()` in [`crates/screens-mcp/src/lib.rs`](../crates/screens-mcp/src/lib.rs).

`screens_inspect_screen`, `screens_a11y`, `screens_render`, `screens_set`,
`screens_move`, `screens_add_node` and `screens_remove_node` take an optional
`breakpoint`. Edits there are stored as overrides that apply from that
breakpoint up; adding a node at a breakpoint shows it only from there, and
removing one hides it. See [Breakpoints](../spec/format-v0.md#breakpoints).

`modes`, such as `{"color-mode": "dark"}`, previews token modes in one reply
(or one export) and changes no design file. `screens_set_mode` is the edit that makes a design use a
mode. Diagnostics that only show up in some modes carry them as `modes`. See
[Collections and modes](../spec/format-v0.md#collections-and-modes).

`locale`, such as `de`, shows another of the project's languages in one reply
(or one export), and changes no file. A layer or name with no translation has
the `lang` it is really in. `en-XA` is a test language made from the source
text, to see what translation would break before there is any, and `ar-XB` is
the source text laid out right to left. A screen that is right to left has
`rightToLeft`, and `padding.left` is then on its right. Icons that point
somewhere, such as a back arrow, need `mirror: true` to turn around there; a
layer that does has `mirrored`, its own or from a layer around it. See
[Strings](../spec/format-v0.md#strings-stringslanguagearb) and
[Right to left](../spec/format-v0.md#right-to-left).

## Two forms of each reply

Replies other than images carry the same JSON twice: as `structuredContent`, and
as minified text in `content`. Which one reaches the model depends on the client.

## Inspect replies

`screens_inspect_screen` leaves out what agents can do without, because its
replies are the longest:

- A layer's empty fields, and those at their default: `opacity` 1, `radius` 0,
  `clip` false. A missing `fill`, `stroke`, `text`, `src`, `a11y`, `component`
  or `children` means there is none.
- The reading order. Call `screens_a11y`.
- The document, at the base design. Call `screens_get_screen`. At a breakpoint,
  or in a `state`, `document` stays: it is the document with those overrides applied,
  which no other tool returns.

`breakpoint`, `state` and `overrides` are there only at a breakpoint or in a state,
and `overrides` only when it has some. `states` is always there, and says
[how far each state has got](#states-and-behavior). `diagnostics` is always there. `textProblems` lists
[text that does not fit](../spec/format-v0.md#text-that-does-not-fit) in the
layout, language and modes asked for, when there is any; `diagnostics` checks
every layout, but only in the source language. `screens_validate`, and the
reply to an edit of a screen, check every language. The `screen` command the
Mac app uses still returns all of this, and `screens inspect` still prints every
layer field.

## Reading part of a screen

A large screen can be longer than a client passes on. `screens_get_screen` and
`screens_inspect_screen` return part of one with:

- `node`: only this layer and what is inside it, with the comments and
  diagnostics about them. Frames stay in screen coordinates.
- `depth`: only this many levels of layers, below `node` or below the screen. A
  layer whose children are left out has `childCount` instead of `children`.

A screen or document with something left out is marked `"partial": true`. Its
breakpoints have only the overrides of the layers it shows. It can't be written
back: `screens_write_screen` refuses it, also with `force`, because that would
delete the other layers. Change single layers instead.

## States and behavior

A screen's [`states`](../spec/format-v0.md#screen-states) are what it shows while
loading, empty or failing, and its [`behavior`](../spec/format-v0.md#behavior) is what
its controls do. The server's instructions and `screens_get_screen` tell agents to read
both before they build a screen in code.

- **What is missing:** `states` in `screens_inspect_screen` lists the suggested states
  and the screen's own, each `designed`, `described` (only when it happens), `notNeeded`
  or `notMentioned`. `screens_project` lists those each screen mentions.
- **Reading one:** pass `state`, alone or with `breakpoint`. One that shows another
  screen, or has no design yet, is an error that says so.
- **Designing one:** pass `state` to the tools that take a `breakpoint` to edit, and not
  both. The change applies in that state at every width. A suggested state is added when
  it is first edited; any other needs its `when` from `screens_set_state` first.
- **Everything else** about a state is in `screens_set_state`.

Tools that work on every layout at once, such as `screens_group`, take no `state`.

## The app's selection

So that "make this bigger" or "fix the spacing here" works with no extra
context, each open Mac app window shares its screen, breakpoint, state and selected
layers in a small JSON file outside the project (nothing lands in git). The
token modes the designer views, such as dark or compact, are left out: people
using the product choose those, so agents work in the defaults. The file is
`~/Library/Application Support/Screens/App State/<project hash>/<window>.json`
on macOS, `$XDG_STATE_HOME/screens/app-state` elsewhere, or
`$SCREENS_STATE_DIR` when set. The file is replaced when the selection,
screen, breakpoint or state changes, and removed when the window closes; files left
by an app that quit unexpectedly are ignored.

`screens_selection` (and `screens selection --json`) read it. With several
windows on the same project, the one the designer used last is described and
the others are listed in `otherWindows`. Layers that were selected but are no
longer on the screen (an agent deleted them) are listed in `missing`. When both a `state` and a `breakpoint` are
shown, an edit takes the `state` alone, as the app's own edits do. A selected
[slot](../spec/format-v0.md#slots) has its name in `slot` and its instance as
`parent`, which is what `screens_add_node` needs to fill it. The MCP
instructions tell agents to call it first when a request doesn't name what it
means.

## Which screen is final

A project can have several versions of a screen: the production one, and
explorations of it. Replies about a screen have its `area`. An `exploration`
names the final screen in `explores`, or has null when there is none yet, and a
`production` screen is final and lists its `explorations`.

The MCP instructions tell agents to:

- generate code from the production screen, unless the person names an
  exploration, and ask when there is no final version yet
- edit the screen the person means: "make this bigger" changes the one open in
  the app, exploration or not

`screens_promote` makes an exploration final. Its description tells agents to call
it only when the person asks.

## Sections

People group screens in [sections](../spec/format-v0.md#sections-sectionsidjson),
such as "Onboarding flow", and leave notes there. `screens_project` lists them in
the order shown, each with its `screens` and `notes`, and a screen that is in one
has its id as `section`. The MCP instructions tell agents that a request about a
section is about its screens, and that its notes say what the designers want.

A section only groups: it changes no screen and no rule. A screen is in one at
most, so adding it to a section takes it out of any other.

`screens_place_screen` changes a screen's section and its place in the screen
order as one edit, with one undo step. `index` counts the production screens in
the section. When `section` is null it counts the screens in no section and the
sections, each as one place. An exploration has no order, so only its section
changes.

## What the designer sees

An edit made over MCP shows in an open Mac app window within half a second. The
layers it changed are outlined briefly and a note says what changed, with Undo.
Edits in quick succession are shown, and undone, together. Nothing tells an
agent when its edits were undone, so read a screen again before building on
earlier edits.

## Enforcement

Every write is validated before it is kept. If it adds an error (a raw color
when `strictTokens` is on, contrast below the project's WCAG level, an image
with no label, a button too small to tap...), the file is restored and the tool
returns `isError: true` with the diagnostics, so the agent can fix and retry.
Pass `force: true` to keep an edit anyway; agents are told to do that only
when the person asks.

In an exploration raw values are warnings, so they are kept. Accessibility
failures are still refused, except in modes the screen is not set to.

Files are written in canonical form, so agent edits make small, readable git
diffs. The server reloads the project before each call, so it sees changes made
on the canvas, in git, or by another agent.

Agents review and commit with their own `git`. `repository` in `screens_project`
says where: its `root`, and whether it is `local`, which means Screens made it
because the project is not in any other repository. The server makes one when it
starts, if needed. A project with a local repository that was moved into another
one also has `surrounding`, with that one's `root`. It keeps using its own until
the person switches in the app, so agents don't. With `synced`, a service such as
iCloud Drive syncs the repository and can damage it, which agents should tell
the person.

## Adding a tool

1. Add or reuse a command in [`crates/screens-ffi/src/commands.rs`](../crates/screens-ffi/src/commands.rs).
   Writes must go through `guarded` so they are validated and can be undone.
2. Describe the tool in `tools()` in `crates/screens-mcp/src/lib.rs`, with an
   input schema and a description written for an agent, and map its name to
   the command in `call_tool`.
3. Add a test in `crates/screens-mcp/tests/protocol.rs` and a row to the table
   above.

## Changing a client's setup

`screens mcp setup` has its setups in
[`crates/screens-core/src/agents.rs`](../crates/screens-core/src/agents.rs). Change
one there and in [Connect a client](#connect-a-client) together: a test fails when
they differ. Leave out settings that skip approval.
