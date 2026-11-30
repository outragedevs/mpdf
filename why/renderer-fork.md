# Why two renderer crates come from our own fork of craft-libs

**Decision:** mPDF builds `hayro-interpret` and `hayro-syntax` from `outragedevs/craft-libs`,
branch `mpdf/render-fixes`: the revision upstream pins for `craft-pdf`, plus our rendering fixes.
Every other crate of craft-libs stays on upstream's pin. Approved by the owner on 2026-11-30.

**Why:** v0.22.0 moved the renderer out of this repository into craft-libs, and three behaviours
the v0.21.1 renderer had did not make the move: Type 3 text in clip-only mode drew as filled
text, a semi-transparent text stroke composited over its fill, and a form without resources
nested in another form lost the page's named properties. The defects are inside the library, so
they cannot be fixed from this repository, and upstream had not fixed them by v0.23.0. Copying
the two crates into `vendor/` would have brought font files back into the repository.

**So:** when the upstream pin moves, rebase the fixes in the fork first, then move both pins
together. Keep the patches small and in as few files as possible. A fix that upstream has taken
is dropped from the fork. Nothing is proposed upstream from the fork (`why/upstream-by-hand.md`).
