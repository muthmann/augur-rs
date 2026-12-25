# ADR 043: Help Inside The Application Comes From The Guides

- **Status:** Accepted
- **Date:** 2026-12-25

## Context

The guides in `docs/` explained the application, but nobody reads them while a
camera is running. Tooltips repeated parts of them and drifted apart from both
the guides and the code. A laboratory computer often has no network, and an
installed version can be older than the documentation on the web.

## Decision

1. **The user guides are compiled into the application** and are the only source
   of its help. There is no second set of texts.
2. **Help appears where the question arises.** A `?` next to a section shows that
   section of the guide. A known error message carries a **What to do** link to
   its row in `troubleshooting.md`. The help window (`F1`) has all guides and a
   search.
3. **The user interface refers to sections by file and heading.** Tests fail when
   a heading disappears, when a link in any document leads nowhere, or when the
   shortcut table in `gui.md` differs from the shortcuts in the code.
4. **Plugins bring their own text** in the `help` field of `plugin.toml`. The host
   shows it and does not interpret it.
5. **Links to technical notes and decisions open on GitHub**, because they
   are written for developers.

## Alternatives

- **A web page.** It fails without a network and describes the newest version, not
  the installed one.
- **Texts in the code.** They would be a second place for the same statements.

## Consequences

- Changing a heading in a guide can break the build of the tests. That is
  intended.
- The guides must stay readable for users. Details for developers belong into
  `docs/features/`.
- The program grows by the size of the guides, about 60 kB.

See [In-App Help](../features/in-app-help.md).
