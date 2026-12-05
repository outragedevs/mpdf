# Template buttons: cover sheet and stamps — design (short)

Status: approved by the project lead under the owner's standing autonomy, 2026-12-06 (owner reviews afterwards).

## Intent

Office staff put the same cover sheet behind the first page of a report and the same signature
with an office stamp onto pages many times a week. Today that means the background dialog or Add
image, a file picker and manual placement. Two buttons cut each job to one or two clicks.

## What the user sees

- **Cover sheet button: one click.** It puts the configured cover-sheet picture behind the page
  shown in the view. The picture is stretched to the whole page, so it fills the page even when
  the proportions differ. It sits under the page's text and images. Clicking again on the same
  page replaces the cover instead of stacking a second one. Undo (Strg+Z) removes it.
- **Stamp button: two clicks.** The first click opens a small list of people. The second click,
  on a name, puts that person's picture, a signature with or without a stamp, onto the page shown
  in the view, under the text. It lands about the middle of the page, a little right of centre,
  at a sensible size, and is selected so it can be dragged or resized at once. It behaves like an
  image added with Add image and "behind the text". Undo removes it.
- **Hidden when not configured.** Both buttons are hidden until their files are configured, so
  installations outside the office see nothing new.

## Where the files come from

Changed by the owner on 2026-12-06: the pictures are compiled into the binary.

- **A private build input, like `CRAFT_FONTS_DIR`.** `PDFCRAFT_TEMPLATES_DIR` names a folder at
  build time. `crates/templates/build.rs` embeds `cover.png` (or `cover.jpg`) and every PNG or
  JPEG in its `stamps/` subfolder, each stamp named by its file stem. The layout and its checks
  are in `crates/templates/src/embed.rs`.
- **Nothing personal is in the repository.** The repository is public, so the folder lives
  outside it and is never committed. CI never sets the variable.
- **Unset, nothing is embedded.** Both buttons are hidden, and everything builds and tests
  pass. Tests use synthetic pictures.
- **Set, it must be right.** An unreadable file, a file that is not a PNG or JPEG, a picture over
  its size limit (16 MiB for the cover, 4 MiB for a stamp), an empty, repeated or badly spaced
  name, or a stray file fails the build with a message.
- **The list shows the names** in alphabetical order. Adding a person means adding a file and
  building again.
- **White backgrounds become transparent.** A stamp picture without transparency gets its
  near-white background made transparent when it is placed, so a scan on white paper works. A
  picture that already has transparency is used as it is.
- **No runtime setting.** There is no folder preference and no machine-wide variable.

## Placement in the interface

- **Today:** both buttons go on the right side, at the top of the current side rail.
- **After the classic layout:** they move to their own group at the top of the right tool strip.
  The classic layout is in `2026-12-06-classic-layout-design.md`.

## Constraints

- **Existing commands only.** The engine already has both operations: a background from an image
  file behind the content (`doc_background`, `edit.background`, with `replace`) and an added image
  behind the content (`page_add_image` with `behind`, moved and resized with `content_update`).
  The buttons call these and need no new PDF writing. Whether stretching to fill needs a new
  option on the background command is the builder's call.
- **Headless.** Per AGENTS.md §3 the two actions are also automation tools with end-to-end tests:
  cover sheet on page N (`cover_sheet_add`); stamp by name on page N (`stamp_picture_add`); list
  the stamps (`stamp_picture_list`). Whether stretching to fill needed a new option: it did,
  `stretch` on the background (also on `doc_background`).
- **Never crash.** A broken build input fails the build, not the app. A picture the app still
  can't use gives a message, and the button never crashes or loses work.
- **Synthetic test pictures only**, made for the tests.

## Approaches considered

1. **Buttons calling the existing background and add-image commands (chosen).** Small, reuses
   tested code, and undo and saving behave like the manual way. The pictures were first to come
   from configured files; they are now embedded (approach 2).
2. Office pictures compiled into the build from a private folder. First rejected, because
   every new person needs a new build; chosen by the owner on 2026-12-06 instead of
   configured files.
3. A general "macro" or action recorder. Rejected for now: far bigger, and the owner asked for
   these two jobs.

## Left to the builder

- Exact stamp size: proposal, the picture's longer side at about 35 % of the page width.
- The near-white threshold.
- Icons: Lucide, coloured to match the right tool strip.
