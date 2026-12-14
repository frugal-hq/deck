---
name: deck-ui
description: UI and UX rules for the Frugal Deck renderer (src/renderer). Use before adding or changing any screen, dialog, control, style, state, or UI text in Frugal Deck, and when porting an approved preview or auditing its UI consistency.
---

# Deck UI

Frugal Deck is a dense, dark, terminal-first desktop app. Every screen is a tool, not a page. Hallmark's floor applies (tokens, `:focus-visible`, no `transition: all`, reduced motion); its page rules (hero, 80 words, container, section gaps) do not.

Files: `src/renderer/tokens.css` (tokens), `base.css` (reset), `app.css` (components), `index.html` (markup), `app.js` (behavior).

## The design

Deck has one design, set in December 2026 by the approved previews below. It replaces every older look in the app. Every screen, including ones with no preview (dialogs, command palette, menus, toasts and undo bar, handoff box, editor box, tooltips, empty states, Deck Rec, Deck Snap, Deck Sketch), uses the same tokens, controls and patterns described here, so the whole app reads as one piece. An older component that does not match this design is a bug to fix, not a pattern to copy.

## Reference previews

The reference implementations live in `~/.frugal-deck/previews/<name>/index.html`:

| Preview | Screen |
|---|---|
| `principal` | main window: title bar, tabs, sidebar, stage, info panel, tools popover |
| `proveedores` | Settings: collapsible nav with subsections, Providers, Extensions, Tools > Dictation; replaces `ajustes` |
| `ajustes` | Settings, variant A (`data-v="a"`, groups as surfaces); superseded by `proveedores` |
| `conversacion` | a chat's earlier sessions above the terminal |

When a screen has a preview, the preview is the spec and every rule below yields to it. A screen without one follows the closest preview: a dialog looks like the Settings models dialog (`.mdl`), a list like Settings rows or the main window's activity list, a menu like `.menu`, a form like the MCP Add panel. A new screen big enough to need its own look gets a preview first, approved by the user before any code.

- Port, do not reinterpret. Copy its markup structure, class names and CSS declarations as written: same tokens, same sizes, same literal px and rem values (`5px`, `0.6875rem`, `22px`), same order of groups and rows, same hint text under every row.
- Replace existing markup and CSS for that screen. Do not keep old components because they "already exist", and do not round values to the nearest size token below.
- Only its demo scaffolding stays out: the variant picker (`.picker`), sample data, and its mock `<script>`. Real data and behavior come from `app.js`.
- Preview text is Spanish or English sample copy. Ship it as English keys in `locales/en.json` and translate into all 15 base locales. No Spanish string in markup or code.
- After porting, compare the real build with the preview side by side, screenshot per section, and fix every visible difference before handing back.
- When the user asks for a change the preview does not have (for example a lighter conversation background), apply it and update the preview to match.

## Tokens

- No literal colour, font, radius, z-index or duration in `app.css`. Use a token or add one to `tokens.css` first. The previews' `:root` tokens and `tokens.css` must stay identical; add a missing preview token to `tokens.css`.
- Spacing and sizes: tokens first. A literal px or rem is allowed when a preview uses it, and for 1px rules and optical nudges.
- Text sizes: `--text-xs` (meta, chips), `--text-sm` (body, controls), `--text-md` (titles), and `0.6875rem` for dense meta where a preview uses it (limits, console, activity meta). `--text-display`, `--text-section`, `--text-title` belong to the heading reset only.
- Weights: 400 body, 500 headings, names and selected items.

## Sizes

| Token | Px | Use |
|---|---|---|
| `--size-control-xs` | 24 | inline actions in a row or card, group-title actions, avatar |
| `--size-control-sm` | 28 | default `.btn`, selects, fields, search, keys, title bar buttons, chips |
| `--size-row` | 32 | list rows, sidebar rows, settings tabs, menu items, options |
| `--size-control` | 36 | form inputs in dialogs, account and entity tiles, switch width |
| `--size-control-lg` | 40 | the palette query only |
| `--size-chrome` | 46 | title bar, terminal dock |

- An icon button is square: width = height = its size token.
- Icons: `--icon-sm` (12), `--icon` (16), `--icon-lg` (20), and 18px for provider marks in tiles where the preview uses it.
- Radius: `--radius-pill` for controls, rows, chips, menus, options; `--radius-card` for surfaces (dialogs, popovers, groups, cards, textareas, code); `--radius-sm` for kbd, steppers and marks; `50%` for circles.
- Z-index: `--z-*` only.

## Components (as the previews define them)

- **Buttons:** `.btn` (control fill, 28 high), `.btn--accent` (the main action: accent fill, accent ink), `.btn--ghost` (no fill, muted, highlight on hover), `.btn--icon` (square), `.btn--danger` (destroys data). Hover brightness 1.14, active 0.92 with scale 0.97, disabled muted with `cursor: not-allowed`. Busy: `aria-busy="true"` + `disabled`.
- **Field family:** select, number field (`.field` with unit and stepper), shortcut keys (`.keys`), search input. All share: hair border `--color-rule`, `--color-paper-3` fill, `--shadow-inset`, `--radius-pill`; hover border `--color-rule-2`; focus or open: accent border plus `--shadow-ring`.
- **Select:** native `<select>` with `appearance: base-select`, a `selectedcontent` button, chevron picker icon, options with a hint line (`.opt` + `small`) and a right meta (`.opt__meta`), and a checkmark.
- **Switch:** `input.switch[type=checkbox][role=switch]`, 36 by 20, accent when on. Never a custom div toggle.
- **Segmented:** `.seg` with radio inputs inside labels; selected = control fill with a small shadow.
- **Settings rows:** `.group` > `.group__title` (muted, outside the surface) > `.group__rows` (paper-2 surface, `--radius-card`, padding-inline `--space-md`). `.row` = text left (`.row__label` plus a `.row__hint` on every row) and control right (`.row__ctl`), hair rule between rows, `.row__warn` for a warning line. Entities (servers, plugins) use `.ent`; accounts use `.acct` cards in `.accts`.
- **Floating (menus, popovers, pickers):** `--color-control-2`, `--shadow-float`, `--radius-card`, no border, padding `--space-2xs`.
- **Tooltips:** the `principal` preview's `.tip`, one style for every tooltip in Deck: inverted chip (`--color-ink` fill, `--color-paper-3` text), `--radius-sm`, padding `--space-2xs` / `--space-xs`, `--text-xs`, max-width 16rem, fade and slide in, shortcut as a `kbd` at the end (`data-kbd`). Text from `data-tip`, never the native `title` tooltip. Activity rows open the preview's hover `.card` instead. The Tooltips setting (above, below, never) still applies.
- **Dialogs:** native `<dialog>` with `showModal()`, `--color-paper`, `--radius-card`, `--shadow-card`, scrim backdrop. Title `--text-md`/500, close button top right, actions bottom right: Cancel (`.btn--ghost`) then the primary (`.btn--accent`). Escape and Cancel close it and focus returns to the opener.
- **Code and logs:** `--font-outlier`, `--color-paper-3`, inset shadow, `--radius-card`, `--color-ink-2`.

## States

Every interactive element is a `<button>`, `<a>`, or native form control, never a `div` or `span` with a click handler. Each has hover (text fields change border), `:focus-visible`, `:disabled` (muted, `cursor: not-allowed`, no hover), and `:active` for buttons.

Every panel that loads data shows loading, empty (with what to do next) and error (with the message and a retry). Load from cache first and refresh in the background when the data is slow to fetch.

## Feedback

- Irreversible or destructive (deletes data, signs out, closes a busy chat, grants trust): `askConfirm` dialog, danger button labelled with the verb ("Delete server"), never "OK" or "Yes".
- Reversible (archive, unlink, move): act now, then `showUndo`. No confirm.
- Success not already visible on screen: a short status next to the control or the undo bar. Never silent.
- Errors: inline next to the control that failed. A modal only when the user must decide something.
- Never `alert()` or `confirm()`.

## Copy

- Source strings in English, sentence case: buttons, titles, tabs, menu items. Every string goes through `t()` with a key in all 15 base locales.
- Buttons are verbs or verb phrases: "Save", "Add server", "Close chat". No "OK".
- Terms: **chat** is what the user works in; **session** only for Claude Code session files or IDs. **Remove** takes something out of Deck and keeps the data; **delete** destroys it. **Account**, never profile. **Sign in / sign out**.
- Errors say what failed and what to do. No "Error:" prefix, no stack traces.
- Ellipsis (…) on a control that opens a dialog for more input, and at the end of progress text. Never three dots.

## Checklist before handing back

0. `node test/ui.check.mjs` and `node test/locales.check.mjs` pass.
1. Every screen with a preview matches it side by side in the real build, section by section.
2. No Spanish (or other non-English) source text in `index.html` or `app.js`.
3. Every new interactive element has hover, `:focus-visible`, `:disabled`.
4. Every new async panel has loading, empty and error.
5. Every new action follows Feedback; every new string follows Copy.
