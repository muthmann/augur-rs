# In-App Help

The application explains itself with the guides from `docs/`. [ADR 043](../adr/043-embedded-help.md) says why.

## What the user sees

- `F1` or `Help ▸ …` opens a window with all guides, a search, and the shortcuts.
- A `?` next to a section of the user interface shows the matching section of the guide in a small window.
- A known error message has a **What to do** link with the advice from [Troubleshooting](../troubleshooting.md).
- A `?` on a plugin card shows the plugin's own help.

## How to maintain it

| Task | Where |
| --- | --- |
| Correct a text | In the guide. There is no second copy |
| Add a guide to the help window | `GUIDES` in `augur-gui/src/help/mod.rs` |
| Add a `?` to a section | One line in `topics!`, then `help::button(ui, Topic::…)` |
| Add advice for an error | A row in `troubleshooting.md` with the fixed part of the message in backticks in the first column |
| Add help to a plugin | `help = """…"""` in its [`plugin.toml`](./dynamic-plugins.md) |

`help/markdown.rs` draws headings, paragraphs, lists, tables, code, and links. Links between guides stay in the window,
all others open on GitHub.

Tests in `help/mod.rs` check that every topic and every link in the documentation leads somewhere, and that the shortcut
table matches the code.
