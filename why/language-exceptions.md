# Why some companion components are not written in Rust

**Decision:** the owner allows a language other than Rust for a companion component that the host
system does not let us write in Rust: an Outlook add-in (a COM add-in for classic Outlook, a web
add-in for new Outlook), a printer component, a shell extension. Each such component lives in its
own folder outside `crates/` and `apps/`, and is not linked into `mpdf` or `mpdf-cli`. Approved by
the owner on 2026-11-30.

**Why:** Outlook loads only COM add-ins (classic) or web add-ins (new), and the Windows print
spooler and Explorer load only components built to their own interfaces. The rule "Rust only, no
`unsafe`" in `AGENTS.md` protects the app that opens files from strangers; it cannot be met inside
those hosts.

**So:** the app, the CLI, the engine and every crate stay Rust with `unsafe` forbidden. Use the
exception only where a study shows Rust cannot do it, and say in the pull request which host
forces it. A companion component does the least it can and hands the document work to the
engine. PHP is never allowed.
