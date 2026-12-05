# Classic layout — design

Status: approved by the project lead under the owner's standing autonomy, 2026-12-06. The owner
reviews it afterwards.

## Intent and why

Older office staff used Acrobat Standard 2020, the classic pre-2023 layout, for six years. mPDF's
window today follows the 2023+ "new Acrobat": an All tools pane on the left, mode tabs, a floating
quick-action bar, and page number and zoom in a right rail. The staff look for things where they
used to be and don't find them. The goal is a layout they recognise on the first day:

- a menu bar;
- one fixed toolbar row under it;
- a tool row with a close button when a tool is open;
- a strip of coloured tool icons on the right that opens a tool pane;
- page navigation on the left.

Success: someone who used Acrobat 2020 finds open, print, page navigation, zoom, comment,
highlight, sign, page organising and stamps without help.

## Goals

- **A new layout, "Klassisch",** is the default for every installation, existing ones included.
  An installation that was on the current layout switches once, on its first start after the
  update.
- **The current layout stays** selectable as "Modern", in Preferences and in the View menu.
- **Behaviour and placement follow Acrobat 2020:** order, grouping, defaults and keyboard toggles.
- **A calm, light-grey look** with a clear highlight for the active tool and tool icons coloured
  per tool.

## Non-goals and anti-goals

- **No Adobe artwork.** No Adobe icon, graphic or artwork is copied, traced or imitated
  (AGENTS.md §1.1). Icons stay Lucide, tinted per tool, and the colours are our own choice. Only
  the arrangement and the behaviour follow Acrobat.
- **No Adobe strings beyond ordinary words.** Ordinary German words are used as Acrobat uses
  them: Datei, Bearbeiten, Anzeige, Fenster, Hilfe, Drucken, Speichern, Suchen, Kommentar,
  Schließen. Other labels use mPDF's existing German catalog text, or new plain descriptive German
  where none exists.
- **No cloud features.** No cloud, share, account, star or upload buttons; mPDF has no network.
- **No removed features back.** Nothing listed in `why/removed-features.md` returns.
- **Failure:** a layout that looks like Acrobat but moves or hides a function staff use daily, or
  that breaks the Modern layout for those who choose it.

## Window structure (Klassisch)

Top to bottom:

1. **Window title bar**, system or own as today.
2. **Menu bar: Datei, Bearbeiten, Anzeige, Fenster, Hilfe.**
   - mPDF's current Sign menu folds into Bearbeiten or Werkzeuge, as the builder judges.
   - The existing commands are regrouped into these menus. Datei > Schließen is Strg+F4.
   - F9 hides and shows the menu bar.
3. **Tab bar.**
   - At the left: "Start" (mPDF's Home) and "Werkzeuge" (mPDF's All tools view).
   - Then one tab per open document, with a close button on the tab and overflow arrows when
     tabs don't fit.
   - Strg+Tab and Strg+Umschalt+Tab switch tabs.
4. **Main toolbar, one row, left to right:**
   - Speichern (greyed when unchanged), Drucken, Suchen;
   - a divider;
   - previous page, next page, the page box "x / n" (editable; Enter jumps);
   - a divider;
   - Auswahl (active by default), Hand;
   - Verkleinern, Vergrößern, the zoom box (editable percent with a drop-down of presets and fit
     modes), a fit drop-down (fit page, fit width), read mode;
   - a divider;
   - the quick tools: Kommentar, Hervorheben, Ausfüllen und Signieren.

   The quick tools are customisable with the existing hotbar picker, which now edits this
   cluster. A right-click on the toolbar offers that picker and "Werkzeugleisten ausblenden" (F8).
   The active tool's button is highlighted.
5. **Tool row.** It appears under the main toolbar while a tool is open, and only one is shown at
   a time.
   - Left: a thin accent strip in the tool's colour, then the tool's name in bold.
   - Then the tool's own buttons: today's tool panels and controls for that tool, laid out as a
     row where they fit and as the right pane where they don't.
   - Right end: an outlined "Schließen" button that closes the tool and returns to the plain view.
     Esc does the same when focus is on the page.
   - Opening another tool replaces the row.
6. **Body.**
   - **Left navigation strip**, closed by default: narrow, with icon buttons for page thumbnails,
     bookmarks, attachments and layers, plus the other existing side panels when relevant (form
     fields, signatures, tags). Clicking a button opens that panel to the right of the strip;
     clicking it again closes it. F4 toggles. The panel width can be dragged. These are today's
     side panels, moved to the left.
   - **Page area**, as today.
   - **Right tool pane:**
     - Expanded: a search field, then a list of icon and label rows, then "Weitere Werkzeuge",
       which opens the Werkzeuge tab.
     - Collapsed: an icon-only strip with the same icons. A small triangle on the divider
       collapses and expands it, and Umschalt+F4 hides or shows it.
     - Default entries: PDF erstellen, Dateien zusammenführen, PDF bearbeiten, PDF exportieren,
       Seiten organisieren, Kommentieren, Ausfüllen und Signieren, Scans verbessern (OCR),
       Schützen, Stempel. Use the existing catalog names and keep the order.
     - While a tool is open the pane shows that tool's panel, as Acrobat shows the comment list or
       the format panel.
     - The office template buttons (`2026-12-06-template-buttons-design.md`) get their own group
       at the top of the strip, shown only when configured.
7. **No status bar**, as in Acrobat. Page number and zoom live in the main toolbar, and the right
   rail's navigation cluster is not shown in Klassisch.

Read mode and full screen keep their current behaviour. The floating quick-action bar is not
shown in Klassisch; its tools live in the main toolbar cluster.

## Look

- **Light grey** chrome and toolbars, white pane backgrounds, thin dividers.
- **Icons** at 20–24 px with labels where Acrobat shows labels: the tool row, and the right pane
  when expanded.
- **Tool colours:** each right-pane tool has its own colour, used for its icon and its tool-row
  accent.
- **Active state:** a soft blue highlight on the active toolbar button and a coloured square
  behind the active right-pane icon.
- **Size:** the existing interface-size setting scales everything; Klassisch should stay
  readable at 125 % for older eyes.
- **Theme:** the existing Light, Dark and System choice still applies; Klassisch defines its
  light palette first, then a matching dark one.

## Settings and automation

- **One preference, `layout`, "classic" or "modern".** It is persisted with the other
  preferences, defaults to classic, and the one-time switch happens when the stored value is
  absent.
- **Where to change it:** Preferences > Oberfläche and Anzeige > Layout.
- **Headless control:** a control-channel option, like `hotbar-side`, and the UI test harness can
  set and read it, so tests and agents can drive both layouts (AGENTS.md §3).
- **Existing settings keep working:** panel sides, interface size and theme. In Klassisch the
  fixed parts (tools right, navigation left) ignore the side switches.

## Constraints

- **Every rule in AGENTS.md applies:** never crash, layering, page-input rules, German strings in
  `LOCAL_DE` for strings mPDF adds, Lucide icons with attribution, and no CI changes.
- **No function becomes unreachable.** Every command reachable in Modern is reachable in Klassisch
  through a menu, the toolbar, the right pane or the Werkzeuge tab. A test walks the command
  registry and checks this.
- **Both layouts are tested.** UI tests cover both. Screenshots through `--control` check the
  real interface: plain, a tool open, the left panel open and the right pane collapsed, at 100 %
  and 125 %.
- **CPU painter:** the software painter tracks damage per frame. A fixed toolbar must not redraw
  every frame; a quiet window stays at 0 drawn pixels.

## Approaches considered

1. **A new Klassisch layout as default, Modern kept as an option (chosen by the owner).** It gives
   familiar placement on day one, takes nothing away, and reuses the panels, tools and hotbar
   picker.
2. **Rearranging the current layout through existing switches** (tools right, rail left, hotbar
   docked top). Rejected: it is cheap, but it doesn't give the fixed toolbar row or the tool row,
   so staff would still search.
3. **Replacing the current layout entirely.** Rejected: it leaves no way back for people who
   prefer the current one.

## Decided by the lead (owner asleep, standing autonomy)

- **One-time switch** to Klassisch for existing installations.
- **The Sign menu folds** into the five classic menus.
- **The default right-pane entries and their order** are as listed above.
- **Phasing** is the builder's: shell first (menus, toolbar, tool row, left strip, right pane),
  then look and polish, behind the preference, so each phase can merge without breaking Modern.

## Open, to confirm with the owner on an Acrobat 2020 machine (not blocking)

- **Datei, Bearbeiten, Fenster and Hilfe:** exact contents and order.
- **The zoom box's preset list.**
- **"Seiten organisieren" or "Seiten verwalten"** in the German Standard edition.

## Left to the builder

- How each tool's controls split between the tool row and the right pane.
- Exact colours and sizes.
- Code structure: a layout trait or separate chrome functions.
- The order of phases and pull requests.
