# Why scripts in documents do not run on their own

**Decision:** scripts that a document would run by itself (when it opens, when a page is shown or
left, on a timer) are off by default in mPDF and are enabled by a setting. What the user starts
on purpose, such as a form button or a field calculation, keeps working. Decided by the owner on
2026-11-30.

**Why:** mPDF opens files from strangers, and the office rarely needs documents that act by
themselves. The feature arrived with v0.22.0, and three review rounds in a row found defects in
it: unbounded work on the interface thread, state attached to the wrong field, lost events.

**So:** do not turn the default on, and do not carry over an upstream change that does. New kinds
of automatic script go behind the same switch.
