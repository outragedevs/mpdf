# Why mPDF never opens a connection

**Decision:** the app, the CLI and the installer never contact a server: no update check, no
self-update, no telemetry, no links to a publisher. A document's own web links open in the browser
only after the user confirms.

**Why:** mPDF is installed by an administrator on machines that handle confidential documents. A
program that calls out on its own would have to be assessed and blocked there, and an unexpected
connection costs the trust the fork exists for.

**So:** never add or carry over a dependency or a feature that opens a connection, and never bring
back what the fork removed for this reason. When an upstream change needs the network to be
useful, say so and mark it "needs the owner's decision". The rule is in the first section of
`AGENTS.md`.
