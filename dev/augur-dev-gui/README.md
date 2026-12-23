# AugurRS development launcher

Runs the normal GUI plus [Clicket](https://github.com/muthmann/egui-clicket): click an element, comment on it, and
get a ticket with its source line.

```bash
just dev-gui
```

Without `just`: `cargo run --manifest-path dev/augur-dev-gui/Cargo.toml`.

Tickets land in `feedback/` at the repository root, which git ignores. To have them worked on, tell an
agent to "work through the open tickets in `feedback/`", or use "Copy open tickets for agent" in the
app. GitHub and server delivery are switched on in [`egui-clicket.toml`](./egui-clicket.toml).

The launcher is its own workspace on purpose: the released programs and CI must not depend on
egui-clicket. Until that crate is published, the path in [`Cargo.toml`](./Cargo.toml) has to point to a
local checkout of it.
