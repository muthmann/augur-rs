# Collapsible GUI Panels

## Summary

The settings panel and the analysis panel can be hidden independently. Icons at the far left and
far right of the menu bar do this, next to the panel each of them controls.

## Behavior

- `⌘B` and `⌘J`, and the `View` menu, do the same
- a hidden panel leaves no strip behind; the icons stay where they are, so the way back is visible
- both panels can be resized by dragging their edge (settings 224–400 px, analysis 260–520 px)
- both panels and the preview start with a header of the same height, so their lines meet
- both panel bodies scroll
- panel visibility does not reset plugin enablement or camera settings

When the analysis panel is hidden, plugins still run if they are enabled. Hiding the panel only affects layout.

## Files

| File | Role |
|---|---|
| `augur-gui/src/app/ui_shell.rs` | Menu-bar toggles and side-panel layout |
| `augur-gui/src/theme.rs` | Shared panel header and frames |
| `docs/gui.md` | User-facing GUI workflow documentation |

## Verification

- open the GUI
- hide and show each panel from its menu-bar icon
- confirm long settings/plugin content scrolls to the end
- confirm the preview resizes and no plugin/camera state is lost
