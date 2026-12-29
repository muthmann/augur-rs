# ADR 045: Plugin Images In The Main Preview

- **Status:** Accepted
- **Date:** 2026-12-28
- **Extends:** [ADR 006](./006-host-view-registry.md)

## Context

Image processing libraries produce finished colour images: voxel grids, time surfaces, and optical
flow with their own colour codes. A plugin could only hand over one number per pixel
(`Image2dV1`), which the host then coloured itself, and only in a tab. Users compare such an image
with the scene, so it belongs where they look: in the main preview, with zoom, ruler, and marks.

## Decision

1. **A colour image is a dataset kind.** `RgbImage2dV1` holds 8-bit RGB and the time span it
   covers. The host shows the colours as they are and offers no contrast or colour map for it.
2. **A view can ask for the main preview.** `HostViewPlacement::Preview` behaves like `Window` and
   is also listed in the preview's mode menu under "From plugins". The user chooses; a plugin
   cannot switch the preview by itself.
3. **The image must cover the sensor**, so that marks, ruler, and ROI stay correct. Anything else
   is refused with a reason, stays available as a tab, and Augur shows its own image instead.
4. **The preview says whose image it is and how old.** The status line names the plugin and, if
   the image covers another time than the events on screen, how far it is behind or ahead (ADR 033).
5. **The ABI stays at v7.** The vtable is unchanged, both additions are new values in the data that
   passes through it. An older host cannot read them, so a plugin that uses them must set
   `min_augur_version` to 3.3.0. The host checks that before it loads the library.

Three gaps in the host stood in the way and are closed as well:

- Pausing a replay dropped all plugin results without computing the image on screen again.
- Stepping back to an image that was already shown kept the plugin results of the image before.
  The results of an analysis run still stay.
- Controls that depend on another setting appeared only seconds after the change.

## Alternatives

- **A new vtable entry for images.** Every plugin would need a rebuild, and the existing dataset
  path already offers caching, tabs, export, and analysis runs.
- **Drawing through the overlay API.** Overlays are marks on top of an image. A million filled
  pixels per frame do not fit it.
- **Any image size, scaled to fit.** Marks and ruler would silently be wrong for a cropped or
  rotated image.

## Consequences

- A 1280 × 720 image takes 2.8 MB per update. The host requests it only when its generation
  changes.
- Analysis runs export the last image as `.png`.
- Without plugins the mode menu looks as before.
