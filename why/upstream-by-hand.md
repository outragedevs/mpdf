# Why upstream changes are carried over by hand

**Decision:** the `upstream` remote is fetched and never pushed to. Its changes reach `main` by
hand, release by release, after review and tests, through a pull request. Crate and package names
stay `pdfcraft`, as do the `PDFCRAFT_*` environment variables.

**Why:** this fork removes things upstream keeps adding to (the update check, the publisher's
links, its brand) and renames the programs and data folders. A plain merge would bring those back
unnoticed. Keeping upstream's crate names is what keeps the hand-carried changes small.

**So:** never merge or rebase `upstream/main` wholesale, and never propose a change back from this
repository. When a change from upstream touches something the fork removed or renamed, name it in
the report and leave the choice to the owner. The rules are in the first section of `AGENTS.md`.
