# AugurRS Design System

The look of the application: colors, spacing, and the rules every surface follows. The tokens and
helpers live in `augur-gui/src/theme.rs`. Use them instead of literal colors, sizes, or stock egui frames.

## Principles

- Color is for data. Panels, lines, and text stay neutral; the accent marks focus and links.
- Light is the first-class theme, dark mirrors it. Both must be readable.
- One primary action per surface.
- The interface is dense, with thin lines and small radii, and without decorative shadows or colored
  card edges.

## Tokens

| Group | Names |
|---|---|
| Surfaces | `bg_0` (window) to `bg_4` |
| Lines | `line`, `line_strong`, `line_subtle` |
| Text | `fg_0` (strongest) to `fg_4`, `ink` for the strongest marks |
| Accent | `accent`, `accent_hover`, `accent_press`, `accent_weak`, `focus_ring` |
| Status | `status_success`, `status_info`, `status_warn`, `status_error`, `status_record` |
| Spacing | `sp::SP_0` to `SP_8`: 2, 4, 8, 12, 16, 20, 24, 32, 40 px |
| Radii | `radius::R_1` to `R_4`: 2, 4, 6, 8 px |

`theme::palette_for_visuals(ui.visuals())` returns the palette of the current theme.

Data colors do not change with the theme:

- `POLARITY_ON_RGB` (magenta `#E83EB0`) and `POLARITY_OFF_RGB` (cyan `#00B8D4`) are the only polarity
  pair: 2D preview, 3D view, statistics, and line profile.
- `ROI_AMBER` and `ROI_CYAN` are for ROIs and annotations.
- The intensity colormaps are scientific data colors and are not themed.

## Helpers

| Helper | Use |
|---|---|
| `panel_header`, `panel_title` | Header of every column, 34 px high, so the lines of the panels and the viewer meet |
| `collapse`, `section_subhead` | Sections inside a panel |
| `card_frame` | Plugin and layer cards |
| `inspector_row`, `field_label` | Label and value; label with unit |
| `chip` with a `Tone` | Short status |
| `primary_button` | The primary action of a surface, in the accent colour of both themes |
| `record_button` | Record and stop. The only red button |
| `icon_button`, `icon_toggle_button`, `pill_cluster` | Toolbars and segmented controls |
| `window_title` | Titles of floating tool panels |
| `wrap_row`, `centered_row` | Rows of buttons or chips |

## Rules

### Rows of buttons use `wrap_row`

A side panel wraps text. In a plain `horizontal_wrapped` row, a button that does not fit breaks its label
one letter per line. `theme::wrap_row` moves the whole button to the next line. Rows of prose keep
`horizontal_wrapped`.

`Ui::horizontal_centered` centers vertically. Use `theme::centered_row` with `button_row_width` to center
a row horizontally.

### Reserve panel footers first

A `ScrollArea` with `auto_shrink([false, false])` takes all remaining height, so anything added after it
is invisible. Claim a footer such as `Apply Settings` before the scroll area, as a bottom panel inside the
parent.

### Never touch `ui` or `ctx` inside a `data_mut` or `memory_mut` closure

The closure holds the context lock, which is not reentrant. A call such as `rect_contains_pointer` or
`input` inside it freezes the window without a panic or a log line. Compute the value first:

```rust
let hovered = ui.rect_contains_pointer(rect);
ui.ctx().data_mut(|d| d.insert_temp(id, hovered));
```

`app::store_hover_state` does this for hover states, and
`storing_hover_state_never_reenters_the_context_lock` guards it.

### Read-only means legible

Do not wrap a whole section in `add_enabled_ui(false, …)`: its header can then no longer be opened.
`settings::section` disables only the body. A disabled control says in its tooltip why it is disabled.

### Do not say things twice

- A toast confirms what the user cannot see, such as the path of a saved recording. A started preview is
  visible and gets none.
- Warnings and errors stand below the status line without a click. Numbers go into the Statistics window.
- A shortcut is taught in the tooltip of its control, not in a separate line.
- `App::canvas_cta_visible` tells other surfaces that the empty preview already shows the primary action.

### Empty states

`host_views::empty_state` centers the message where the data would be.

## Host-View Dock

- Views open as tabs below the viewer. A view chip on the plugin card opens or focuses the tab, a
  right-click opens the view in its own window.
- The dock keeps the ids of tabs whose view is currently missing, because the registry is empty for a few
  frames after a plugin reload. It draws only tabs that resolve.
- Default tabs are added only once and remembered between starts, so closed tabs stay closed.
- 3D scatter layers belong to the 3D view and never appear in the dock.
- Tabs scroll and leave room for the controls. The dock clips its contents to its own area.

## Checking a Change

Look at the change in both themes, with narrow side panels, and in the 2D, split, and 3D layouts. Then:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test -p augur-gui --locked
```
