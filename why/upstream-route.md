# Why mPDF carries v0.22.0 and stops before v0.23.0

**Decision:** mPDF carries upstream v0.22.0 over as one release and does not move to v0.23.0 for
now. Decided by the owner on 2026-11-30.

**Why:** v0.23.0 replaces the interface layer, which this fork tuned for terminal servers without
a graphics card (partial repaint, frame caps, reduced effects); none of that exists upstream, so
the move would cost that work again without a measured gain. v0.23.0 also adds code paths that
open connections and dependencies under licences outside the allowlist in `AGENTS.md`.

**So:** an upstream-scout report recommends releases after v0.22.0 only with a measurement on a
terminal server and a list of what would have to be removed. Single fixes from later releases may
be carried over one by one when they do not depend on the new interface layer.
