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

- **Nothing personal is shipped.** No picture, name or path of the office goes into the
  repository or the binary.
- **Two settings: a cover-sheet file and a stamp folder.** Both are read when the app starts.
  Preferences gets a section for them, German labels in `LOCAL_DE`. A machine-wide default comes
  from an environment variable, so an administrator can set it once for every user on a terminal
  server; the per-user preference overrides it.
- **The list shows file names.** Each PNG or JPEG in the stamp folder is one entry, and the list
  shows its file name without the extension, sorted alphabetically. Adding a person means adding
  a file; no rebuild.
- **White backgrounds become transparent.** A stamp picture without transparency gets its
  near-white background made transparent when it is loaded, so new files scanned on white paper
  work without preparation. A picture that already has transparency is used as it is.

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
  cover sheet on page N; stamp by entry name on page N; list stamp entries.
- **Never crash.** A missing folder, an unreadable or huge picture, or an empty folder gives a
  message the user can act on, and the button never crashes or loses work.
- **Synthetic test pictures only**, made for the tests.

## Approaches considered

1. **Buttons calling the existing background and add-image commands with configured files
   (chosen).** Small, reuses tested code, and undo and saving behave like the manual way.
2. Office pictures compiled into the build. Rejected: the repository is public, and every new
   person would need a new build.
3. A general "macro" or action recorder. Rejected for now: far bigger, and the owner asked for
   these two jobs.

## Left to the builder

- Exact stamp size: proposal, the picture's longer side at about 35 % of the page width.
- The near-white threshold.
- The environment variable's name, `PDFCRAFT_*` like the others.
- Icons: Lucide, coloured to match the right tool strip.
