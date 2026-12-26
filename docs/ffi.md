# The C interface and its commands

`screens-ffi` is the JSON command set the Mac app and the MCP server use. See
[architecture.md](architecture.md) for where it fits.

## C interface

The C interface is seven functions, declared in
[`include/screens.h`](../crates/screens-ffi/include/screens.h):

- `screens_open(path, &error)` opens a project and returns a handle. It may run
  on any thread; the handle is then for one thread at a time.
- `screens_call(handle, request_json)` runs one JSON command and returns a JSON
  reply. Free it with `screens_string_free`.
- `screens_remote_call(path, request_json)` runs a command that can take many
  seconds without a handle, so on any thread ([which ones](#git)).
- `screens_read(path, fonts)` and `screens_take(handle, reading)` read files that
  changed without holding up the session ([how](#outside-changes)).
- `screens_render_metal(...)` draws a screen, all its layouts, or every screen
  into a Metal texture. What it laid out is kept, so a redraw lays out only the
  screens that changed.
- `screens_close(handle)` releases it.

## Commands

Strings are UTF-8 and NUL-terminated. Every request is `{"cmd": "...", ...}`
and every reply is `{"ok": true, ...}` or `{"ok": false, "error": "..."}`. The
commands are in
[`src/commands.rs`](../crates/screens-ffi/src/commands.rs):

| Command | Writes | Purpose |
| --- | --- | --- |
| `project` | | Name, breakpoints, `designSystem` (its `name`, if the resolver file gives one, its `files` and how many `tokens` it has, and the [`library`](../spec/format-v0.md#libraries) it comes from: its `path`, `missing` if it can't be used, and the tokens the project `overrides`; a file or component of the library's has `library: true`), token collections, screens, `explorations`, [`sections`](#sections), components, canvas background |
| `screen` | | Everything the canvas needs for one screen: resolved tree, document, overrides, reading order, diagnostics, `textProblems`, the text that doesn't fit in the language and modes shown, and its [area](#areas) |
| `document`, `component`, `tokens`, `breakpoints` | | Stored documents and token values. A `component` with states has a `stateOrder`, the order they apply in; in `project`, that is its `states`. Each token row lists the `fields` it is meant for and its `scopes`, if its file gives any, and has `library: true` when its value is from the project's library; `tokens` with `field` returns only the tokens meant for that field |
| `token` | | Everything about one `token`, in `modes`. `token` is its row as in `tokens`, with its `description`, the `file` that sets it, the token it refers to (`alias`), and its value in words (`text`) or why it has none (`problem`). `collections` has the same for each mode of the collections that change it, also through an alias, with `token` null where a mode leaves it out. `uses` lists the screens, components and templates whose file names it, each with its `layers`: the layer's `id` (left out for the screen's own background), its `field`, and `at`, the breakpoints or `prop=value`s that set it when the base design doesn't. `tokens` are those that refer to it, and `breakpoint` the one it is the width of |
| `component_usages` | | Every place that uses a `component`, as `uses`. The same reply as [`screens usages --json`](cli.md#usages-component), which describes it |
| `component_preview` | | A picture of a `component` with its default props and once for each variant and state or, with a use's `in`, `id`, `layer` and `through`, of that screen, component or template in the first layout that shows the use. Replies with `png` (base64), `width`, `height`, the `layout` shown, and `marks`: the `rect` of the use, or of each variant and state with its `label` (`size=small`, `state:focus`) |
| `snap` | | The step of a size `field`'s scale nearest to `value` points, or with `step` `next` or `previous` the one after or before it: `snap` with its `token`, `reference` and `value`, or null past the end. The scale is the tokens scoped to the field, or every size token when none is; `none: true` adds zero without a token (leave the field out). With `reach`, for projects that allow raw sizes, only a step nearer than that many points counts (and at most a quarter of the way to the next); otherwise `snap` is `value` as a whole number with no `token`. `tokens` is false when the design system has no size for the field |
| `spacing` | | An auto layout frame's (`node`) `gap` and `padding` in points, and the `gaps` between its layers as `rect`s on the screen, `horizontal` ones between layers side by side. With `rightToLeft`, the padding's `left` is on the right. Null for other layers |
| `path` | | A path's (`node`) `subpaths`, each with `closed` and its `anchors`: `x`, `y` and the handles `in` and `out`, all in screen points. Null for other layers |
| `fonts` | | The font families in the project's `assets/`, each with its `family` name and `files`, and the names of the others `installed` on the computer |
| `font_styles` | | The `styles` a font `family` comes in: its `weights`, in hundreds, and whether it has an `italic`. Null when it is missing |
| `validate`, `a11y` | | Diagnostics and reading order |
| `hit` | `x`, `y`, `slack` | The node at a point. `slack` is how many points from a path's outline still count (3 by default); the app passes more when zoomed out. Inside a path's outline, the path wins over a frame behind it |
| `board` | | Where each breakpoint's frame sits when all are shown side by side |
| `all_screens` | | Where every screen's base design and each section's area sit when all are shown at once, in points: `screens`, in reading order, each with its `id`, `section` if it is in one, `x`, `y`, `width` and `height`, `sections`, each with its place, `columns` (screens in its fullest row) and `edges` (where its right edge would be with 1 screen in a row, 2 and so on), and `notes`, each with its `id`, `section`, place and `screensBefore`, how many of `screens` are read before it. Nothing is stored: places come from the screen order and each section's `columns` (5 where there is none). `x` can be negative. The same in every mode and language |
| `render`, `export_png` | | A PNG as base64, or written to a path |
| `export_svg` | | A screen, or one layer (`node`), as `svg` text, or written to `path` |
| `set`, `move`, `add_node`, `remove_node`, `write_screen` | yes | Edits. `set` on one side of a padding, such as `layout.padding.top`, keeps the other sides, also when they were stored as one value. With `keepStrings: true` and no `force`, it refuses plain text over a reference to a string. `write_screen` refuses a document marked `partial`, which has only some of the layers. `add_node` puts a layer in a frame (`parent`) or, with an instance as `parent`, in its [slot](../spec/format-v0.md#slots) `slot`, which can be left out when there is one; `index` then counts the layers in that slot |
| `add_path` | yes | Add a path layer: `node` has its id and look, and the shape is in screen points as `subpaths`, as `d`, or as the `points` of a freehand stroke to fit curves to within `tolerance`, `closed` or not. Takes `parent`, `slot` and `index` as `add_node` does |
| `edit_path` | yes | Change a path's points with a list of `edits`, each with an `op`: `move`, `handle`, `removeHandle`, `insert`, `delete`, `smooth`, `corner` or `close` (`PathEdit` in `core::path`). Points are `[subpath, index]`; replies with the `points` to select. `preview` takes `edits` too |
| `convert_to_path` | yes | Turn a rect or an ellipse into a path that looks the same |
| `combine` | yes | Combine sibling shapes (`nodes`) by `op`: `union`, `subtract`, `intersect` or `exclude`. The bottom one becomes the result, named in the reply's `node`. Layers are shared, so this changes every layout |
| `import_svg` | yes | Add an SVG file's text (`svg`) as a frame (`id`, `name`, `label`) of paths, with `ink` in place of black and `currentColor`. Takes `parent`, `slot` and `index` as `add_node` does. Replies with `warnings` about what it left out |
| `set_mode` | yes | Set the `mode` of a token `collection` on a screen, or on a frame or instance (`node`); a null `mode` inherits again |
| `reorder_node` | yes | Move a layer to `index` among its siblings; at a `breakpoint`, stored as its `childOrder`, and a null `index` removes that |
| `move_into` | yes | Move a layer into another frame (`parent`; null for the top level), or an instance's `slot` as `add_node` does, at `index` among the layers there, read in the order shown at `breakpoint`. The layer tree is shared, so it moves in every layout; in auto layout it loses `x` and `y`, elsewhere it keeps where it is drawn and a `fill` size becomes fixed. Its own frame: `reorder_node` |
| `templates` | | Templates for new screens |
| `new_screen` | yes | A new screen from a `template`, or a copy of the screen `from`, at a size. `area` is `production` (the default) or `exploration`. An exploration made `from` a screen needs no `id` or `name`: it gets the next free ones, such as `home-b` and "Home B". The reply has both |
| `add_breakpoint`, `remove_breakpoint` | yes | Breakpoints on a screen |
| `set_state`, `remove_state` | yes | What the [state](../spec/format-v0.md#screen-states) `name` says besides its look: `when`, `announce`, `focus`, `shown` (another screen) and `notNeeded`. Fields left out stay, and null removes one |
| `rename_state` | yes | Give the state `name` the name `to`. Layers that show it follow. Refused when `to` is taken |
| `set_component_field` | yes | Set one `field` of a `component`'s layer (`node`), everywhere it is used. Plain text over a prop or a string is refused unless forced. Checked against the whole project |
| `set_component_state`, `remove_component_state` | yes | How a `component` looks in the [state](../spec/format-v0.md#component-states) `name`: `when`, `announce`, `overrides` by layer and `variants`. Fields and layers left out stay; a layer given replaces what the state changed on it, and null removes it. Checked against the whole project |
| `set_behavior` | yes | What a layer (`node`) [does](../spec/format-v0.md#behavior): `action`, `goesTo`, `shows`, `rules` and `notes`, changed as in `set_state`. `screenNotes` replaces the notes on the whole screen |
| `comments` | | Open (or all) comments across the project |
| `add_comment`, `reply_comment`, `resolve_comment`, `remove_comment` | yes | Review comments and their threads on a screen |
| `create_component` | yes | Turn a layer into a component and an instance, as one undo step over both files. Texts become props, and an accessible name that repeats one follows its prop |
| `set_canvas_background` | yes | Set or clear (`null`) the project's canvas color for `appearance` `light` or `dark` in `screens.json`; not an undo step |
| `promote_to_token` | yes | Turn a layer's raw color or size (`field`) into a new token (`token`) and point the field at it, as one undo step over the screen and the token file; replies with `file` and `reference`. The file is always the project's own |
| `set_token_mode` | yes | Give a `token` a `value` of its own in one `mode` of a `collection`, or take it away with null; replies with the `file`. A color can be CSS and a size a number. Refused when the mode has no token file of the project's own that only it uses |
| `import_tokens` | yes | Import a token `file` (a full path, or relative to the project), the JSON or CSS `files` of one design system under a `name`, or a DTCG `document` under a `name`, with any JSON files in `dark` as its dark mode, as one undo step over that token file, the one for its dark values and the resolver file, checked against the whole project. Replies with `file`, `tokens`, `skipped`, `replaced`, `changes` (null for a new file, or as in [`tokens import`](cli.md#tokens-import-file---dark-file---name-name---check----overwrite)), `dark` (null, or the `file`, `tokens`, `collection`, `mode` and what they are `from`), `keepsDark` (the tokens whose dark value is still the project's own, as the files give none), `listedIn`, `used` (false when `screens.json` lists other token files) and `diagnostics`: warnings about the file and, with `force`, the errors it added. `check` writes nothing and replies with the first five of those and `keepsDark`. It is refused when it would lose changes that are not from an import, unless it is to `overwrite` |
| `strings` | | Every string, with its translation in `locale` and a `todo` (`untranslated` or `stale`), the wider language it is `from` if any, and `uses`, how many places refer to it; with `todo: true`, only those. `preview` takes `strings` and `stringsLocale` in place of a field, to show words before `set_strings` saves them |
| `set_strings` | yes | Set `strings`, an object of texts by id, in `locale` or the source language, and `descriptions`; null removes one. Checked against the whole project, and one undo step over every string file |
| `extract_strings` | yes | Turn plain text into strings: `strings` is a list of `{node, field, id}` on a `screen`. With a `component` in its place, the text is the component's own, `{prop, id}` is the default of a text prop, and the edit is checked against the whole project |
| `promote` | yes | Make the exploration `screen` the production version. It replaces the screen it explores, or with `asNew` becomes one of its own. Refused while it has any error as a production screen, also with `force`. With `check` it writes nothing and replies `screen` (the id it would have), `replaces`, `replacedChanged` (the screen it replaces has another design than when this copy of it was made), `ready` and `diagnostics` |
| `reorder_screen` | yes | Move a screen to `index` in the screen order in `screens.json`; an undo step |
| `new_section` | yes | Make a [section](#sections) with a `name`, and optional `screens`, `columns` and `notes`. Without an `id` it gets one from the name. One undo step, also when screens leave another section |
| `set_section` | yes | Change a `section`: only what is given of `name`, `columns` (null to clear), screens to `add` and `remove`, and `notes` by id, each with `text` and `after` (null deletes the note). `addNote` adds one without naming its id |
| `place_screen` | yes | Put a `screen` in a `section`, or in none when that is null, at `index` among the production screens there. With no section, a section counts as one place. One undo step |
| `reorder_section` | yes | Move a `section` by moving its production screens together in the screen order, the first to `index` among the other screens. Writes only `screens.json` |
| `remove_section` | yes | Delete a `section` and its notes; its screens stay. Replies with `removed` |
| `set_strict_tokens` | yes | Turn the `strictTokens` rule `on` or off in `screens.json`; not an undo step |
| `parse_color` | no | A CSS color (`css`) as the sRGB `hex` the canvas draws |
| `plan_platform` | | What the design system needs for another `platform`: `changes` (each `id`, `message`, `from`, `to`, `included`), `notes`, and the new `problems` by file. `changes` in the request, a list of ids, includes only those. The same reply as [`screens add-platform --json`](cli.md#add-platform-platform---check---only-change), which describes it |
| `add_platform` | yes | Make those changes, as one undo step over `screens.json` and a token file, checked against the whole project. `applied` is false when there were none |
| `plan_library` | | What using the [library](../spec/format-v0.md#libraries) in the folder `path` would do, or none when that is null: the `path` as `screens.json` would have it, the library it `replaces`, how many `tokens` and which `components` and `collections` come or go, the `overrides`, and the new `problems`. `path` can be a full path or relative to the project |
| `attach_library`, `detach_library` | yes | Do that, as one undo step over `screens.json`, checked against the whole project. The same reply |
| `undo`, `redo` | yes | Step through this session's edits and the outside changes it picked up; replies with `outside` (whether the step was an outside change) and `files` |
| `reload_if_changed` | | Reload if any project file changed on disk. A change made outside the app (an agent, the CLI, git) becomes one undo step, and earlier steps still undo after it; `outside` lists its `files`, or is null. With `track: true`, as the Mac app sends, the session also keeps what is needed for the commands below With `later: true`, changed files are only listed: `pending` says to read them, with their `fonts` or not, through [`screens_read`](#outside-changes) |
| `outside_changes` | | What the outside changes a person has not seen yet did, as one `group` (`id`, `steps`, `files`, `undoable`) and the `screens` that look different, with how many layers were changed, added, removed or only moved. Compares for about `budget` milliseconds at a time: call it again until `done` |
| `outside_layers` | | The layers of `group` to point out on `screen`, at a `breakpoint`, in a `state` and in `modes`: each `id`, `title`, `state` and `rect`, a removed layer where it used to be |
| `close_outside` | | The person has seen `group`: the next outside change starts another. Writes nothing |
| `undo_outside` | yes | Undo every step of `group` at once. Refused when `steps` is not how many there are (more came in), or after a later edit in the app |
| `git_status` | | The project folder's git state: `branch`, `upstream`, `remote` (where a first push goes, without an upstream), `ahead`, `behind`, `added` and `removed` lines, and `changes` (each `path`, `oldPath`?, `state`, `kind`, `staged`, `added`, `removed`). `repo` is false outside a repo. `history` says which repo it is: its `root`, whether it is `local` (made by Screens for this project alone), the `surrounding` repo a local one could switch to (`root`, `name`, the person's `choice`, and the `commits`, `branches` and `stashes` only the local one has), the `backup` of an earlier local history, and, for a local one in a synced folder, `synced`: the `service`, such as `iCloud Drive`, and whether the person was `told` |
| `git_prepare` | | Give a project outside any repo a local one. `created` is false when it is in a repo already. Commits nothing |
| `git_choose` | git | For a project with a local repo inside another: `choice` is `switch` (use the other one; replies with the `backup` its own went to), `keep`, `later`, or `restore` (put the backup back) |
| `git_told_synced` | git | Remember that the person has seen the warning about a synced folder |
| `hold_files`, `release_files` | | Keep the session off the project's files while git works on them on another thread; see below |
| `git_diff` | | One changed file (`path`) as a unified diff against the last commit |
| `git_screens` | | Screens that look different from the last commit: `commit` and `screens` (each `path`, `oldPath`?, `name`, `state`, how many `layers` differ, and whether the design is `different` at all). `affected` ones have an unchanged file but look different; `causes` lists the changed components, tokens and images they use |
| `git_compare` | | One screen (`path`) against the last commit: its `layouts` (the base design and each breakpoint, then the same in each designed state, named by `screenState`, and whether it is the same), and, at `breakpoint` and in `state`, both versions' sizes or errors, the screen's own changed `fields`, and the `layers` that differ with where each one is in `before` and `after` |
| `git_render` | | A PNG (base64) of a screen (`path`) as `version` `before` (the last commit) or `after` (now), at `breakpoint`, in `state` and at `scale` |
| `git_commit` | git | Commit every change in the project folder, and nothing outside it, with `message`; replies with the short `commit` hash |
| `git_discard` | yes | Put `paths` (or, without it, every changed file) back as they are in the last commit; new files are deleted. One undo step, so undo brings the changes back, but not in `outside_changes` |
| `git_branches` | | Local `branches`, and remote ones with no local branch (each `name`, `current`, `remote`, `worktree`?), most recently committed to first |
| `git_switch` | git | Switch to `branch`, keeping uncommitted changes; refused when that would lose some, or when the project is not on that branch. Not an undo step: undo steps on files the switch changed are dropped |
| `git_create_branch` | git | Make `branch` from the current commit and switch to it, with any uncommitted changes |
| `git_fetch`, `git_push` | git | Get the current branch's new commits without changing files, or send its commits (and make the branch on the remote the first time; never forced). These use the network, so they go through `screens_remote_call`, which takes no session and runs on any thread |
| `git_pull` | git | Bring in what `git_fetch` got, keeping uncommitted changes: merges, or rebases where git is set up to. Changes git calls a conflict are merged by layer, token and field where they go together. It either works completely or changes nothing. When a person has to choose, the reply has `conflicts`: `upstream`, the `mine` and `theirs` commits, and `files` with their `clashes` (each `key`, `kind`, `title`, what `mine` and `theirs` did, and the `fields` that differ). Send the choices as `resolve`: `{"mine", "theirs", "choices": {path: {key: "mine" or "theirs"}}}`. Not an undo step, like `git_switch` |
| `setup_suggest`, `setup_place` | | Look for an app in a folder and suggest a new project for it; see [Project setup](#project-setup) |
| `setup_create` | yes | Write the new project |
| `agents`, `agent_setup` | | The agents Screens can connect to (each `id`, `name` and whether it has a setup for a `team`), and the setup for one `agent`, or its `team` version: the reply of [`mcp setup --json`](cli.md#mcp), where each step also has the `text` to paste. They go through `screens_remote_call`, with the project's folder. They write nothing |
| `pr_list` | | The `open` pull requests on GitHub (each `number`, `title`, `body`, `url`, `author`, `mine`, `branch`, `base`, `current`, `fork`, `draft`, `decision`, `checks`, `conflicts`, `head`), the `defaultBranch`, the merge `methods` the repo allows, and whether the person `canMerge`. When they can't be read, `unavailable` says why (`noGh`, `signedOut`, `notGithub` or `noRemote`) and `web` is a page to open instead |
| `pr_fetch` | | One pull request (`number`) read again as `pull`, with its commits downloaded: `before` (where its branch left the base) and `after`. Changes no files or branches |
| `pr_create` | git | Push the current branch and open a pull request with `title`, `body`, `base` and `draft`; replies with its `url` |
| `pr_review` | | Submit a review of `number`: `verdict` (`approve`, `comment` or `requestChanges`) and `body`. Refused unless its last commit is still `head` |
| `pr_merge` | | Merge `number` on GitHub by `method` (`merge`, `squash` or `rebase`) if its last commit is still `head`. `result` is `merged`, or `queued` when GitHub will do it later |

Screen commands take an optional `breakpoint`. Edits at a breakpoint are stored
as overrides that apply from that breakpoint up.

Commands that show or edit one design of a screen also take an optional `state`. Reads
show it on top of the `breakpoint`; edits store overrides in the state, and refuse a
`breakpoint` with it. A state the screen doesn't have yet is added. `default` is the
normal design. Commands that change every design at once, such as `group`, refuse
`state`. `screen` replies with the `state` shown and, in `states`, how far each one
has got (`designed`, `described`, `notNeeded` or `notMentioned`); `project` has the same
for the states each screen mentions, and `a11y` in a state has its `arrival`.

`asShown: true` is for an editor that shows a state at a breakpoint, as the Mac app
does. An edit then goes to the `state`, and `breakpoint` only says what is on the
canvas. A state with no design of its own is shown as the normal design, and the
first edit gives it one. Without `asShown`, both are errors. `screens_render_metal`
takes a `state` the same way, and `publish_state` shares it with agents.

Commands that show a screen or tokens (`screen`, `preview`, `a11y`, `hit`,
`board`, `tokens`, `token`, `path`, `component_preview`, `render`, `export_png`, `export_svg`, `git_compare`, `git_render`) take
optional `modes`, such as `{"color-mode": "dark"}`, to preview in place of the
screen's own. The Mac app passes the same to `screens_render_metal`. Nothing
about a preview is stored; `set_mode` is the edit. `publish_state` ignores
`modes`: what the designer views is not shared with agents. `export` takes
`modes` for its images, and `allModes` to add every other mode.

The same commands, except `tokens`, `token`, `git_compare` and `git_render`, take an
optional `locale`, such as `de`, to show another language. `project` lists the
project's as `locales`, and the design's own as `sourceLocale`. `export` also takes `allLocales`.
`screens_render_metal` takes it too.

`render` and `export` take an optional `textScale`, such as `2` to show all text
at 200%, and `export` also `addTextScales`, a list. `render` then replies with
`textProblems` too, the text that doesn't fit at that size.

### Project setup

These make a project, so there is none to open yet. They go through
`screens_remote_call`, whose `path` is the folder to look for an app in.

- `setup_suggest` scans that folder and replies with what was `found` (`apps`,
  `tokens`, `looksLikeTokens`, `projects`, `skipped`, `truncated`) and a
  `suggestion`: the `setup`, the `reasons` for its values, what is `inTheWay` in
  its folder, the `codeRoot` it could have, and, with nothing to import but files
  that look like tokens, `tokenHelp`: the `text` to show and a `link`. Of the
  `tokens`, one with `darkFor` is the dark theme of the file it names, and becomes a
  mode when both are imported. Its `kind` is `dtcg` for a `*.tokens.json` file, `json`
  for another JSON file with tokens in it, `tailwind` or `css`. `choices` narrows it to some `apps`, by their `file`,
  or to `platforms`, the one to design first in front. `answers`, in its place,
  has everything a person decided (`Answers` in `core::setup`), and the `setup` is
  then ready to create. It scans again each time.
- `setup_place` gives the `folder` for a `name`, in `parent` or the default
  place, with its `inTheWay` and `codeRoot`. It doesn't scan.
- `setup_create` writes `setup`, a suggested one with any value changed, or the
  one for `answers`, and replies with the `folder`, the `screen` to open first, what an import
  `skipped`, and `diagnostics`. It writes the whole project or nothing, and never
  over a project that is there.

An error that one value causes has its `field`, as in the setup's JSON.

### Areas

Replies about one screen (`screen`, `document`, every edit, the screen in
`app_state` and each row of `project`) say which version is final:

- `area` is `production` for a screen in `screens/`, which is always the final
  one, and `exploration` for one in `explorations/`.
- An exploration has `explores`, the id of its final screen, or null when it has
  none yet.
- A production screen that has explorations lists their ids in `explorations`.

`project` lists explorations apart from `screens`, which has only production
screens, in order.

### Sections

`project` lists the [sections](../spec/format-v0.md#sections-sectionsidjson) in the
order they are shown, and each screen in one has its id as `section`. A section
has its `id`, `name`, `file` and `columns` (null when unset), and as they are shown:

- `screens`: the ids in order, without those that don't exist or that another
  section keeps.
- `notes`: a list in reading order, each with its `id`, `text` and the screen it
  comes `after`, or null before the first.

`new_section`, `set_section` and `reorder_section` reply with that `section` and
the `diagnostics` of its file. A screen added to a section leaves any other, and
notes after a screen that leaves go after the screen before it. `promote` keeps
the design in its section.

## The write guard

Every write runs through `Session::guarded`: it records the
screen's errors, applies the edit, and validates again. If the edit added any
errors, the file is restored and the command fails with the new diagnostics,
unless the request has `force: true`. An edit to a section is checked against the
errors in section files instead, and can't be forced. This is how the design system is
enforced for the canvas and agents alike.

## Undo

Each session keeps its own undo stack of file snapshots. If the file
has changed outside the session since (an agent, the CLI, git), undo leaves it
alone rather than overwrite that work.

## Outside changes

`reload_if_changed` sees that files changed, not who
changed them, so everything says "outside the app". Outside changes join one
group (`outside.rs`) until the person has seen them, undoes one, or edits the
project themself; a discard, pull or branch switch made in the app drops the
group and never starts one. The session keeps the project as it was before the
group and compares it, through `core::review`, with how the group left it, so a
layer written five times counts once and one put back doesn't count. Nothing is
compared while no file changes. Each write stays an undo step of its own;
`undo_outside` undoes the group's together, only while they are the last steps,
so it never takes an edit made in the app with it. When the group counts as
seen is the app's choice: ten seconds with its window in front, or when the
note is dismissed.

Reading a file can take long, such as when a synced folder has to download it.
So the Mac app opens a project on a background thread, and asks
`reload_if_changed` with `later`, which lists the files and reads none. When it
says `pending`, `screens_read` reads the project on a background thread and
`screens_take` gives it to the session, which replies like `reload_if_changed`.
`pending` again means that files changed since the reading began, so the app
reads again. In between:

- An edit goes ahead and is an undo step before the outside change. One that
  would write a file still being read is refused, as it would overwrite newer
  work.
- `undo`, `redo` and `undo_outside` are refused.
- `git_` commands read everything themselves, and wait for it.

Without `later`, as in the MCP server and the CLI, files are read in place.

Changes in the project's [library](../spec/format-v0.md#libraries) are picked up
the same way, but they are not an undo step, as the library is read-only. Token
files outside the project that `tokens` lists are not watched.

## Git

`core::git` runs the person's own `git` (so their identity,
credentials, hooks and signing apply) and limits everything to the project
folder, which can be a subfolder of a bigger repo. Paths in and out are
relative to the project folder.

A project outside any repo gets one of its own (`core::git::local`) when the app
or the MCP server opens it, or `screens init` creates it. It is a normal `.git`
in the project folder, with `screens.local` set in its config. A repo is never
made inside another one, or in the home folder itself, and nothing is committed.

When such a project is moved into another repo, it goes on using its own until
the person chooses. After `switch`, its `.git` is in a folder of its own in
`~/Library/Application Support/Screens/History Backups` (`history-backups`
beside the app state elsewhere), as `history.git`. If the other repo already had
a pointer to the project, which git adds instead of files for a folder with its
own `.git`, the pointer is taken out so the files can be committed. Only repos
with the mark and no remote are offered this, and not when the project is a
submodule of the other repo or ignored by it.

A service that syncs the folder copies a repo file by file and can damage it, so
`core::git::synced` looks for iCloud Drive (also Desktop and Documents when they
are in it), Dropbox, OneDrive and what else macOS keeps in
`~/Library/CloudStorage`. It goes by where the folder is and asks no service.
Only local repos are checked, and nothing is blocked.

`screens_remote_call` takes the commands that use the network, and those that
only use this computer but have to wait for files that a synced folder hasn't
downloaded yet: every `git_` command except `git_diff`, `git_compare` and
`git_render`, and `git_screens` with `commits`. These work with or without a
session; without one, `git_screens` reads the project from the disk. The Mac app
runs all of them in the background:

- `git_status`, `git_prepare`, `git_branches` and `git_screens` one at a time for
  each project. It drops an answer from before a later change it made in git,
  such as a commit.
- `git_commit`, `git_discard`, `git_switch`, `git_create_branch` and `git_pull`
  while its session holds the files, so that an edit is neither lost nor
  overwritten, and a commit has what the person saw. `hold_files` begins that.
  When its reply says `pending`, files have changed that must be read first
  ([how](#outside-changes)); then ask again. Until `release_files`, whatever
  would write is refused and `reload_if_changed` finds nothing. `landed` says
  what the command did: `edit` for a discard, which is one undo step, `commit`
  for a switch or pull, which is none, and nothing when it failed or left the
  files alone. When the reply says `pending`, the files are held until
  `screens_take` has them.
- `git_diff`, `git_compare`, `git_render` and `git_screens` with `commits` in a
  second session on a thread of its own, which keeps the commits it read.

Commands that use the network (`git_fetch`, `git_push` and the `pr_` ones) have
no time limit, so a slow fetch or a sign-in window can take as long as it needs.
They end early in two cases:

- The remote is silent for two minutes. The reply is an error that says so.
  Your own `http.lowSpeedLimit`, `http.lowSpeedTime`, `core.sshCommand` or the
  matching `GIT_` variables are used instead when set. A push over https and
  `gh` have no such limit.
- The app quits. Git is asked to stop and removes its locks. Commands that work
  on this computer only, such as a commit or a merge, are left to finish. If the
  app crashes or is forced to quit, a running command goes on until it is done.

Every command starts with no signals blocked, whichever thread it is called
from. macOS blocks them on background threads, and git can't stop its own
helpers then: a fetch that failed never ended.

`core::review` shows how a screen looked at the last commit. It writes that
commit's project files to a temporary folder, through an index of its own, and
opens them as a normal project, so the old screen is drawn with the old tokens,
components and images. The repo's working tree, index and the session's undo
history are never touched, and the folder is kept until the commit changes.
`git_screens`, `git_diff`, `git_compare` and `git_render` take `commits` (two
full hashes, `before` and `after`) to compare those instead: `mine` and
`theirs` from `git_pull`, or a pull request's from `pr_fetch`. `git_screens` then
also has the changed project `files`, and how many `others` in the repo are not
the project's.
The same comparison runs between two projects in memory for outside changes
(`Review::between`, and `review::glance` for the short version).

Layers are compared after layout, so a change in a component, token or
breakpoint shows up wherever it has an effect. A change that only
shows in a token mode the screen isn't set to, such as a new dark color, is
found by comparing each other mode too, one collection at a time, and listed in
the screen's `modes`. A screen whose own file is
unchanged but that looks different is reported as `affected`, with the changed
files it uses. When either version can't be read, the comparison says so
instead of reporting every layer as added or removed.

### Conflicts

When a pull conflicts, `git merge-tree` works out the merge without the working
tree, and `core::merge` merges each conflicted project file by its parts. A
layer is matched by id wherever it was moved to, and its breakpoint overrides
belong to it. A section keeps the screens and notes both sides added. A choice decides only the fields the two sides disagree on. A file
that can't be taken apart (added by both, deleted by one, or not valid) is
chosen whole.

With the choices made, the core commits the merge and fast-forwards to it, so
git can still refuse if uncommitted work would be lost, and the result never has
conflict markers. Three things differ from `git merge` in a terminal:

- It is a merge commit even where pulls are set up to rebase, as a rebase would
  ask again for each commit.
- Commit hooks don't run. Signing (`commit.gpgsign`) still applies.
- It needs git 2.38. With an older one, or a conflict in a file outside the
  project folder, the pull is refused and the files are named.

### Pull requests

`core::git::Pulls` runs the person's own `gh`, GitHub's command line tool, so
Screens has no sign-in or tokens of its own. It looks in the usual install
folders as well as on `PATH`, which an app opened from the Dock has little of.

The `pr_` commands use the network, so like `git_push` they go through
`screens_remote_call`. A review or merge names the `head` commit the person
looked at and is refused if the branch has moved on. A merge never bypasses the
repo's rules and leaves the branch in place.
