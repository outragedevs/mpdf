# Why two renderer crates and the image codecs come from our own fork of craft-libs

**Decision:** mPDF builds `hayro`, `hayro-interpret` and `hayro-syntax` from `outragedevs/craft-libs`,
branch `mpdf/render-fixes`: the revision upstream pins for `craft-pdf`, plus our rendering fixes
and RDS raster optimizations. Since 2026-12-01 `craft-image-codecs` comes from the same branch too
(below). Every other crate of craft-libs stays on upstream's pin. Approved by the owner on
2026-11-30 (and extended to `hayro` for Phase 5 RDS optimizations on 2026-12-07).

**Why:** v0.22.0 moved the renderer out of this repository into craft-libs, and three behaviours
the v0.21.1 renderer had did not make the move: Type 3 text in clip-only mode drew as filled
text, a semi-transparent text stroke composited over its fill, and a form without resources
nested in another form lost the page's named properties. The defects are inside the library, so
they cannot be fixed from this repository, and upstream had not fixed them by v0.23.0. Copying
the two crates into `vendor/` would have brought font files back into the repository.

**The image codecs.** Converting a TIFF read every directory of the file again for each page,
because the codec could open a page only by its number: a scan of 4,000 pages read 16 million
directories. The list of directories has to be made once and a page opened from it, and that
opening is inside the library. The fork adds it (`TiffBands::open_listed`, and
`TiffBands::open_counted`, which takes the number of pages the caller counted once instead of
counting the list again for every page; two commits), and `crates/create` reads every page
through `open_counted`. `craft-image-codecs` is a git dependency, so its
patch is the `[patch."https://github.com/storytold/craft-libs"]` table of `Cargo.toml`, and the
four crates of the repository it is built with (`craft-dds`, `craft-jpeg`, `craft-metadata`,
`craft-tiff`) resolve to the fork with it, unchanged. The revision `craft-image-codecs` was
pinned to (`a7c6c9d61`) is an ancestor of the fork's base, with the same sources for these five
crates. `cargo xtask pdf-deps` refuses any other package from the fork.

**So:** when the upstream pin moves, rebase the fixes in the fork first, then move all the fork's pins
together. Keep the patches small and in as few files as possible. A fix that upstream has taken
is dropped from the fork. Nothing is proposed upstream from the fork (`why/upstream-by-hand.md`).
