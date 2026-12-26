# Decision: screen states and behavior

Status: accepted, 2026-12-26. For
[issue 158](https://github.com/mikepaggi/Screens/issues/158).
The file format has screen states and behavior, with their checks: see
[the spec](../../spec/format-v0.md#screen-states). The
[CLI](../cli.md) and [MCP server](../mcp.md#states-and-behavior) show and edit them.
The app doesn't yet, and component states are not built.

## Decision

- **A screen's states are overrides on that screen,** stored as breakpoints are:
  only what differs. A state that looks completely different names another screen.
- **State names are a suggested list,** and a team can add its own.
- **Behavior is short text attached to layers,** plus links to the screen or state
  that comes next. It is for people and agents to read. Screens never runs it.
- **Component states are a separate mechanism,** beside variants. An instance says
  which one it shows.
- **Nothing warns about missing states** until a team asks for it. Agents can always
  see which ones nobody has described.

## The example

The Rooms screen of the multi-brand example, with three states added
([rooms.json](../../bench/screen-states/rooms.json)):

| Normal | Loading | Empty | Error |
| --- | --- | --- | --- |
| ![Two room cards, each with a price and a Choose button](../images/states-ready.png) | ![Finding rooms, above two gray placeholder cards](../images/states-loading.png) | ![No rooms free on these dates, with a Change dates button](../images/states-empty.png) | ![We couldn't load the rooms, with a Try again button](../images/states-error.png) |

```json
"states": {
  "empty": {
    "when": "The search worked, and no room is free on the dates.",
    "announce": "No rooms free on these dates",
    "overrides": { "rooms": { "visible": false }, "none": { "visible": true } }
  },
  "error": {
    "when": "The rooms could not be fetched, or took longer than 10 seconds.",
    "focus": "problem-title",
    "overrides": { "rooms": { "visible": false }, "problem": { "visible": true } }
  },
  "signed-out": { "notNeeded": "Signing in is only asked for when booking." }
},
"behavior": {
  "notes": ["The whole page scrolls when the rooms don't fit. Nothing sticks."],
  "layers": {
    "garden/choose": { "action": "Starts a booking for this room.", "goesTo": "booking" },
    "retry": { "action": "Fetches the rooms again.", "shows": "loading" }
  }
}
```

The layers a state adds, such as `none`, are in the screen's normal `children`
with `visible: false`, as layers for one breakpoint are today.

## Screen states

**The suggested names:**

| Name | The screen when |
| --- | --- |
| `loading` | Its content is on the way |
| `empty` | Everything worked, and there is nothing to show |
| `error` | Its content could not be fetched |
| `partial` | Some of the content is there, and some is missing or failed |
| `offline` | The device has no connection |
| `no-permission` | The person is signed in, but may not see this |
| `signed-out` | The person has to sign in first |

The screen's own design is the normal state, called `default`. No state can take
that name. Any other name works, such as `empty-search`, and must have a `when`.

**The fields:**

| Field | Meaning |
| --- | --- |
| `when` | What causes the state, in a sentence |
| `overrides` | Layer id to the fields that change, with the rules breakpoints have |
| `screen` | Instead of `overrides`: the id of the screen shown in this state |
| `notNeeded` | Instead of everything else: why this screen never has the state |
| `announce` | What a screen reader announces when the state appears, without moving focus |
| `focus` | The layer that gets focus when the state appears. Left out, focus stays where it is |

So each suggested state of a screen is one of four things: designed, described
with only a `when`, not needed, or not mentioned.

**Rules:**

- **One state at a time.** If two can happen together and look different, that is a
  state of its own.
- **With breakpoints:** the normal design, then the breakpoints up to the width,
  then the state. The state wins, so a layer it hides stays hidden at every width.
  Layers that only a state shows can still change at breakpoints: the placeholders
  above sit side by side from `md`.
- **With token modes and languages:** no connection. Each state can be shown in any
  of them, and a state can't set a mode.
- **Checks:** every state is checked at every breakpoint like the normal design.
  This is needed: with text too pale to read in the error state only, the normal
  design passed and the state failed.
- **Words** in `announce` can be [string references](translations.md), as people hear
  them. `when`, `notNeeded` and behavior are notes for the team, and stay plain.

## Behavior

`behavior.notes` is about the whole screen. `behavior.layers` is keyed by layer id,
which can be inside an instance, as `garden/choose` is.

| Field | Meaning |
| --- | --- |
| `action` | What happens when the control is used |
| `goesTo` | The id of the screen that opens |
| `shows` | The state this screen changes to |
| `rules` | What input is accepted, one rule in each entry |
| `notes` | Anything else, such as what sticks or what animates |

**Where it stops.** One control has one result, in words. There are no conditions,
variables, timers or data. If the text needs an "if" for more than one case, it
belongs in the team's spec, linked from a note. Motion is left to
[issue 43](https://github.com/mikepaggi/Screens/issues/43).

## Component states

The suggested names are `hover`, `pressed`, `focus`, `disabled`, `selected` and
`invalid`. We tried all but `selected`, on a
[button](../../bench/screen-states/components/button.json) and a
[text field](../../bench/screen-states/components/text-field.json), alone and in
pairs:

![A primary button, a secondary button and a text field in each state and each pair of states. Focus is a thick dark outline, invalid a red outline with an icon and a message, and disabled is gray](../images/states-components.png)

```json
"states": {
  "hover": {
    "overrides": { "button": { "fill": "{color.accent.pressed}" } },
    "variants": { "variant": { "secondary": { "button": { "fill": "{color.surface.subtle}" } } } }
  },
  "focus": { "overrides": { "button": { "stroke": "{color.border.focus}", "strokeWidth": "{border.width.focus}" } } }
}
```

- **Why not an enum prop with variants?** A control has one value for each prop, but
  can be in several states at once, such as invalid and focused. And hover, focus and
  pressed are set by the platform, so they are not props in code.
- **What it takes from variants:** the same overrides, applied after them. `variants`
  inside a state covers a variant that needs its own look. The button needs that for
  hover and pressed: a secondary button with the primary's fill can't be read.
- **Several at once** apply in a fixed order, later ones winning: `hover`, `pressed`,
  `selected`, `invalid`, `disabled`, `focus`. Focus is last so that nothing hides it.
- **Two states can have a look of their own,** named with a `+` in the order above, such
  as `"invalid+focus"`. It applies when both are on, after each of them, and holds only
  what neither gives. More than two work the same way, after the pairs.
- **A disabled control** ignores `hover`, `pressed` and `invalid`. It can still show
  `focus`, as some disabled controls keep it so that people can find them. A
  combination that names `disabled`, such as `"invalid+disabled"`, still applies.
- **An instance shows some** with `"states": ["invalid", "focus"]`. A screen state can
  override that, so a button can be disabled while the screen is loading.
- **`when` and `announce`** work as they do on screens. `announce` can use a prop, such
  as `"{props.error}"`.
- **In code,** the app sets `disabled`, `selected` and `invalid`. A code binding names
  the prop for each: `"states": { "invalid": "isInvalid" }`. The others have none.
- **Web or native?** The names are the same for both. `hover` is for anything with a
  pointer, including iPad and Mac. An app without one leaves it out.

**What the example changed.** The first version of this proposal had:

| First version | What went wrong | Now |
| --- | --- | --- |
| `hover` and `pressed` after `invalid` and `focus` | Hovering hid the red outline, and pressing turned the focus outline gray | They come first |
| `disabled` with every other state | Kept the see-through look of `pressed` | Ignores `hover`, `pressed` and `invalid` |
| `"state": "disabled"` on an instance | Can't show a field that is invalid and focused | A list, `states` |
| No look for two states together | The shadcn/ui button below has a red ring when invalid and focused, and a gray one when only focused | `"invalid+focus"` |
| Low contrast in `disabled` is a warning | All 24 contrast problems left were in `disabled`, so the warning would be constant | Not checked |

**A focus outline needs a new layer field.** Strokes are drawn inside a layer, so on
the primary button the outline touches the fill, and stands out from it by only 2.96:1
in light and 1.86:1 in dark (Harbor). [WCAG 1.4.11](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html)
asks for 3:1 against what is next to it. A ring outside can't be drawn today: a layer
that leaves auto layout can't follow its parent's size, and came out 0 by 0. So
component states should come with an `outline`: a color, width and offset, drawn outside
the layer and taking no space, like CSS `outline`.

## Missing states

`screens_inspect_screen` lists what each suggested state is: designed, described,
not needed or not mentioned. That is information, not a warning.

A team that wants a check adds `"requiredStates": ["loading", "empty", "error"]` to
`rules` in `screens.json`. A production screen that doesn't design one, or say why it
isn't needed, then gets the warning `state-missing`. Explorations don't.

It is off by default because a static screen has no loading state, and a warning
on every screen teaches people to ignore warnings.

## Accessibility

- **Every state gets the checks the normal design gets,** including headings, names
  and target sizes.
- **Status messages.** A designed state with neither `announce` nor `focus` gets a
  warning, because someone using a screen reader may never learn that the screen
  changed ([WCAG 4.1.3](https://www.w3.org/WAI/WCAG22/Understanding/status-messages.html)).
- **Focus must be visible.** A component with an interactive role and no `focus` state
  gets a warning
  ([2.4.7](https://www.w3.org/WAI/WCAG22/Understanding/focus-visible.html)). It is a
  warning so that existing projects keep passing. A `focus` state whose outline has
  less than 3:1 contrast with what is around it gets one too. Screens checks only text
  contrast today, so this is a new check.
- **Not by color alone.** `selected` and `invalid` that change only colors get a warning
  ([1.4.1](https://www.w3.org/WAI/WCAG22/Understanding/use-of-color.html)).
- **Disabled controls:** text contrast isn't checked, as WCAG
  [exempts them](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html).
- **Component states are read out.** `screens a11y` says when a control is disabled,
  selected or invalid. In the example it reads all the text fields the same way.

## Why not the other options

| | Overrides (chosen) | A screen for each state | Notes only |
| --- | --- | --- | --- |
| The example's size | 389 lines, with behavior | 1,279 lines in four files, without it | Not measured |
| Changing the title | One edit | Four, which can drift apart | One edit |
| Can be drawn and checked | Yes | Yes | No |
| A state that looks completely different | Awkward, so `screen` covers it | Natural | Only described |
| What it costs | Hidden layers in the screen's file | Many files | Builders guess the look |

## What we tested

**Drawing and checking.** [apply.mjs](../../bench/screen-states/apply.mjs) turns each
state into a screen that today's Screens can read. All four pass `validate` with no
errors or warnings, at all three widths and in every mode.

**A fresh agent.** We gave [15 questions](../../bench/screen-states/ask.mjs) and one
screen file to agents with no tools and no explanation of the format, and told them to
answer "not specified" rather than guess. Three runs each:

| Right answers of 45 | With states and behavior | Today's file |
| --- | --- | --- |
| Claude Haiku 5.5 | 43 | 45 |
| Claude Sonnet 5.6 | 45 | 45 |

- **The scores can't be compared across columns.** For today's file, the right answer
  to all 15 is "not specified". With the proposal, 12 have a real answer.
- Three questions had no answer in either file: offline, the pressed button, and a
  booking that fails. No agent made one up.
- Both misses were Haiku saying "not specified" when asked what sticks while
  scrolling, though a note says nothing does. It missed a note; it didn't guess.
- We first counted two answers for today's file as wrong because they said "the file
  does not say" in other words, and corrected the grading.

**Component states.** [components.mjs](../../bench/screen-states/components.mjs) does the
same for the button and the text field, in 33 looks. `validate` checks them in both
brands, in light and dark. It caught a real mistake in our example: a pressed secondary
button at 4.18:1. With that fixed, the only errors left are the 24 for disabled text.

We asked the same agents 14 questions about the two components, three runs each. Sonnet
got 42 of 42 right, and Haiku 39.

- Haiku's three misses are one question: what an empty text field shows. It gave the
  default of the `value` prop, "Text". The file doesn't say, but the default invites it.
- Both said "not specified" when asked whether `invalid` or `focus` wins, which is
  right: the file doesn't have the order. So the tools must give agents the final look,
  or the order.

**A component from real code.** Can an agent read the states from a component's source?
We gave four fresh agents (Sonnet three times, Claude Opus 5.6 once) the code of
[shadcn/ui's button](https://github.com/shadcn-ui/ui/blob/7d685c2bd1f478c9227ccf762c5724d98d15bbcd/apps/v4/registry/new-york-v4/ui/button.tsx),
its theme and this format. We compared fill, text color, border, focus ring and opacity
with the same button on shadcn/ui's site, in six variants, light and dark:

| Looks that match | First version | With combined states |
| --- | --- | --- |
| Normal and four single states, each agent | 58 of 60 | 58 of 60 |
| `invalid+focus`, by agent | 2, 2, 2 and 11 of 12 | 12 of 12, all four |
| `invalid+disabled`, by agent | Not compared | 11, 12, 12 and 12 of 12 |

- The two misses in the first row are the link's underline on hover, which the format
  can't draw. Every agent said so.
- All four sizes had the right height.
- In the second run, two of Sonnet's three files had a bracket too many. Both were
  right after one more try with the error message.
- Every accessibility error was contrast in a disabled button.
- It is one simple component with tidy styles, and the agents had the format's rules,
  which name these two combinations. The scripts for this trial are not in the repo.

This shows that the names explain themselves on one small screen and two components, and
that agents can write states for one real button. It doesn't show how well they build
from states, or read harder components.

**Speed.** Each designed state costs what the normal design does, at every width, mode
and language. In the benchmark (21 screens, 20 of them with 200 layers), `validate` takes
about 300 ms with no states, and 1,200 ms with three on each of the 20: about 15 ms for
each state. The budget of 500 ms covers the benchmark, which has no states.

**Older versions of Screens** can't open a screen with these fields: `unknown field
states`. So they are written only when used.

## Answers to the open questions

| Question in the issue | Answer |
| --- | --- |
| One mechanism or two? | Two, with the same overrides. Component states sit beside variants |
| Fixed list, free names or suggested? | Suggested, and can be extended |
| With breakpoints and modes? | The state applies after breakpoints. Modes are separate |
| Warn about missing states? | Only if the team lists them in `requiredStates`. `notNeeded` says one doesn't apply |
| How much behavior? | One result for each control, in words, with no conditions |
| Does hover depend on web or native? | On having a pointer, not on the platform |

## Order of work

1. **Format and core:** screen states and behavior, with checks. Everything else
   needs it.
2. **CLI and MCP server:** show, draw, export and edit a state.
3. **Mac app:** a state picker beside the breakpoints. The first three are built.
4. **Component states:** their own format change with `outline`, after 1. Built, so all four are.

## Tried while building component states

A copy of the multi-brand example showed the button and the text field with `selected`, with
three states at once, and with `disabled` beside two others. All looked as the order says, with
no errors in either color mode. The checks found a pressed button in the starter example
whose text had 4.4996:1 contrast.

![Two buttons and a text field in each state, and in two and three states at once. Focus is a line around the button that stays visible in every combination.](../images/component-states.png)

## Tried with agents

Claude Sonnet 5.6 and Claude Haiku 5.5 each designed states for two screens, and a text field
with six looks, once per task. They got no help with the format.

- **Screens:** all four designs passed `validate` with no errors or warnings.
- **The text field, with only the MCP tools:** neither could give it any look, as no tool
  changed a component. With `screens_set_component_state`, both designed all six.
- **The name a screen reader says** stayed the same whatever the label was, in several of those
  fields. A new component's name now follows the text it repeats, and
  `screens_set_component_field` can change it. In a third run, all four fields had it right.
- **A new color in dark mode** was out of reach without files to edit, so Haiku's red border
  stayed too faint there. With `screens_set_token_mode`, all four fields got a lighter red
  for dark mode, and passed `validate` with no warnings.

## Not checked

- Components with several parts, such as a menu, read from code.
- Screens with many states, where hidden layers could make the file hard to read.
- A layer that needs a different value in a state at each width. For now, use a layer
  that only the state shows.
- Agents that aren't Claude.
