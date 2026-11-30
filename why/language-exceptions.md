# Why some companion components are not written in Rust

**Decision:** the owner allows a language other than Rust for a companion component that the host
system does not let us write in Rust: an Outlook add-in (a COM add-in for classic Outlook, a web
add-in for new Outlook), a printer component, a shell extension. Each such component lives in its
own folder outside `crates/` and `apps/`, and is not linked into `mpdf` or `mpdf-cli`. Approved by
the owner on 2026-11-30.

**Why:** each of these hosts loads only components built to its own interface: classic Outlook
and Explorer a COM component, new Outlook a web add-in, the print spooler a driver or port
monitor. The interface does not name a language, and a COM component can be written in Rust. But
the rule "Rust only, no `unsafe`" in `AGENTS.md` protects the app that opens files from
strangers, and meeting a host's interface in Rust may need `unsafe`, or tooling the host's own
language has and Rust lacks; a web add-in runs as script in any case.

**So:** the app, the CLI, the engine and every crate stay Rust with `unsafe` forbidden. Use the
exception only where a study of that component shows Rust cannot do it within the rules (first
check whether a maintained safe wrapper satisfies the host's interface without `unsafe`), and say in the pull request which host
forces it. A companion component does the least it can and hands the document work to the
engine. PHP is never allowed.
