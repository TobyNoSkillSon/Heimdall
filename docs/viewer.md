# The floating viewer

The viewer is a floating island that shows one file large in the middle of the screen: a report, a page, a picture,
a PDF, a recording. An HTML page in it can ask for its own size, take the trackpad pinch and send the user's choices
back to the agent.

Read this when: you want to open a file or report in the viewer, make a page open at a given size, let a page zoom its
own content on a pinch, have a page send a choice back or save picks, or check the viewer's rendering.
Code: `crates/app/src/islands/tools.rs` (`view`), `crates/islands/src/mac/viewer.rs`,
`crates/islands/src/model/viewer_kind.rs`, `crates/islands/src/model/viewer_size.rs`,
`crates/islands/src/model/page_pinch.rs`, `crates/islands/src/model/zoom.rs`, `crates/islands/src/model/share.rs`.

## Open a file

From the agent, call `islands_view` (schema in `crates/agent/src/mcp_contract.rs`):

| Argument | Type | Rule |
|---|---|---|
| `path` | string, required | an absolute path to a file that exists; anything else is refused |
| `title` | string, 1–40 characters | checked by the island title rules ([island-style.md](../islands/docs/island-style.md)); default: the file name without its extension |
| `actions` | 1–4 `{label, action}` | buttons on top of the viewer; a click comes back as a notice |

The island's id is `view-<file name>` (made safe by `files::safe_id`); pass it to `islands_remove` to close it. Calling
`islands_view` again on the same path reuses the island and stamps `updated`: a viewer that is not open reads the file
anew when it opens; an open one reads it at once (below). With every island hidden (Show Islands off, ⌃⌘,),
`islands_view` turns Show Islands back on, so the viewer it opens can be seen (bug note 2026-11-30T23-00-00), and its
answer says so.

From a shell, the islands CLI does the same (a relative path or `~` is resolved; an `--action` with no `=` uses its
label's slug as the action):

```
islands view <path> [--id ID] [--title T] [--action "Label=action"]...
```

What the viewer does:

- It opens expanded, centred on the display that holds the pointer, or the display the `islands_display` setting locks
  ([settings.md](settings.md)).
- It is never bound to a T3 thread: it stays up until the user closes it (its X; Esc or a click on the title row
  minimises it), so a job island that leaves takes no viewer with it.
- It watches its file and the file's folder (a save by rename is seen; events coalesce over 150 ms). An open viewer
  reloads itself when its file changes, keeping the scroll position where the new page still reaches it, with nothing
  to click (bug note 2026-12-01T12-45-20: "I want the islands to be by default automatically
  reloaded. I don't want to click a button to reload an island."; this replaced night 1116's updated mark,
  `model/viewer_refresh.rs`). Minimised, it reads the file when opened.
- A page in it cannot reload itself once loaded (`location.reload()`, a meta refresh, a navigation to its own
  address are refused, `viewer_refresh::self_navigation_allowed`); links the user clicks and `#fragments` go.
- Closing it pauses audio and video; removing the island stops them.
- ⌘C copies the selection and ⌘A selects all (the helper has no Edit menu, so the viewer sends them itself,
  `mac/viewer_edit.rs`). "Search With Google" in a context menu opens the default browser, not Safari.

## What each kind of file shows

The renderer is picked from the extension, then the UTType, then a UTF-8 sniff (`model/viewer_kind.rs`). Widths are the
widest the island gets by default (`FileViewer::max_width`):

| Kind | Shown as | Widest by default |
|---|---|---|
| Markdown | rendered: headings, lists, task boxes, quotes, code blocks, tables | 50 % of the display, 420–760 pt |
| Text and code | monospaced, coloured by language | 50 %, 420–760 pt |
| Image | fitted to the width at its own resolution; a tall one scrolls | 50 %, 420–760 pt |
| PDF | every page, scrolling; the first page fits whole | 56 %, 480–920 pt |
| HTML, SVG | WebKit, read access to the file's own folder | 56 %, 480–920 pt |
| Video | the system player with inline controls | 56 %, 480–920 pt |
| Audio | play and pause, a waveform, click or drag to scrub | 460 pt |
| Anything else | Quick Look | 56 %, 480–920 pt |
| A missing file | "Not found" | 320 pt |

- Without a size request a viewer is at most 78 % of the display tall.
- Markdown and text show the first 200,000 bytes (`TEXT_READ_LIMIT`), then a "file truncated" line. Text over
  150,000 bytes (`SYNC_TEXT_LIMIT`), PDFs and waveforms load off the main thread; the island resizes when the real
  height arrives.

### Pages render as in a browser

The viewer's WebKit puts one default of the browser's ahead of every page's own styles (`model::viewer_kind::
BROWSER_DEFAULTS_CSS`, zero specificity, so any rule of the page wins): an inline `<svg>` with no `width` keeps within
its box (`max-width: 100%`), as Chromium sizes it. Bug note 2026-11-30T09-58-03: the Job hunt report's arrows, a
`viewBox` and no size in a 26 px grid column, drew hundreds of points wide. Lab case `html-svg-sizes` (fixture
`svg-sizes.html`).

### What an HTML page may load

- Every network load is blocked (`OFFLINE_RULES`: http, https, ws, wss, ftp). A navigation to anything but a
  `file://` URL or `about:blank` is cancelled; a web link the user clicks opens in the default browser instead.
- Pages under a trusted folder may also load HTTPS pictures and video: the islands folder's `docs/` and the folders in
  `FLOATING_ISLANDS_WEB_ROOTS`, which Heimdall sets to its home's `Reports`, `Assistant/Research` and `Assistant/Plans`
  (`crates/app/src/islands/supervisor.rs` `REPORT_DIRS`). The helper refuses a root that is `/`, the home folder or
  above it, or a Downloads or temporary folder (`trusted_root`).
- Why: a downloaded page must not be able to read its folder and send it out.
- Page scripts run only for pages under those trusted folders (`script_access`); anywhere else a page renders as
  static HTML.

### A page that draws nothing

A page can finish loading and still appear blank when its script cannot run. After a page loads the viewer checks it twice before reporting (`model/viewer_paint.rs`).

- What the page has visible: the viewer's own probe (`PROBE_SCRIPT`, which works with page scripts off) counts visible
  text, pictures and controls, canvases and script elements. With page scripts off WebKit keeps no script elements,
  so an empty page's own file is read for its `<script` tags instead (`scripts_in_source`). Only counts leave the page.
- What WebKit drew: a snapshot of the view, read as pixels in memory (128 × 128) and dropped. A solid fill is no paint.

A page with nothing visible is blank at once (with page scripts on it gets a second look a second later, since its
script may build it late); a page with content but no paint is blank only after the second look. A blank page shows
"Nothing to show" and why on a small dark card at its top. The card is see-through around its edges and takes no clicks,
scrolls or focus, so the page under it stays reachable. Its load report says `ok: false`, `blank: <why>` and
`painted`, and `islands_view` answers "Not shown: '<title>' opened blank: <why>." Offline rules that fail to compile
show the same recovery instead of a black view. Heimdall waits up to 4 s for the report.

- Late paint: a page judged blank can still paint, for example with a fade, a late script or a slow picture. Over a
  blank page the viewer arms a watch (`watch_script`) in its own isolated script world (`WKContentWorld`
  `fi-viewer-paint`). Page scripts can neither see the watch nor post to its handler (`heimdallPaint`), and the page
  gains no script or network rights. The watch reacts only to what can bring paint: DOM changes, pictures, video or
  fonts arriving, CSS animations and transitions, and resizes. It posts its generation once, then the viewer looks
  again. A drawn page loses the card and is reported `ok`; a page still blank is watched again. The wait before
  each post doubles from 0.3 s up to 15 s, so a page that keeps changing without painting costs ever fewer looks.
  Nothing runs while nothing changes. A canvas drawn later by a script, with no other change, is not seen by the
  watch, but it shows through the card.
- Hidden windows: WebKit need not draw a viewer off the current Space, minimised, covered or ordered out. A snapshot
  that comes back as a solid fill counts as "nothing drawn" only when the view is really on screen, both before and
  after the snapshot (`pixels_seen`); otherwise the probe decides alone. Paint seen in a snapshot is proof anywhere.
- Order and reloads: every main-frame navigation (`didStartProvisionalNavigation`: the first load, the app's own
  reload, a link to another file) holds its report from the start. A load-script message that arrives before
  `didFinish` therefore cannot report "loaded" before the look. Checks, timers and watch posts left from the page
  before carry an older generation and are dropped. A navigation that fails before showing anything leaves the page
  before on screen, and that page is looked at again with the failure named. Any other failure is reported at once,
  not ok.

## Make a page open at a given size

1. Put the viewer meta in the page's `<head>`, within its first 64 KB (`ASK_SCAN`):
   ```html
   <meta name="heimdall-viewer" content="width=1500, height=1000">
   ```
2. Give the numbers in CSS px at zoom 1, which equal points. They size the page's own area (the web view), not the
   island's 48 pt title row (`look::BODY_TOP`), its 16 pt margins or its action rows.
3. Open the page with `islands_view` or `islands view`.
4. Check it offscreen at real size (lab build, see [Check it](#check-it)):
   `VIEWER_SHOTS_PAGE=/abs/page.html FloatingIslands --viewer-shots <out> islands/lab/fixtures` writes
   `viewer-page.png`.

The rules (`model/viewer_size.rs`):

- Either key may be left out: `width=1500` alone sets the width and keeps the default height.
- Only the first `<meta name="heimdall-viewer">` counts, and only HTML pages are read. Names and keys are case-blind;
  quotes may be single, double or none; pairs part at commas, semicolons or spaces; `width = 1500` reads as
  `width=1500`; a `px` or `pt` suffix is allowed.
- A number that is not finite, under 1 or over 10,000 (`ASK_MAX`) counts as not given.
- The viewer opens at the asked size up to the display's room: the display width less 16 pt, and the height under the
  menu bar and the notch row, 8 pt in (`viewer_room`). A page asking more gets the room.
- The island is never smaller than 320 × 144 pt: 320 wide, and the title row, margins, action rows and 80 pt of
  content tall (`viewer_min`).
- A page that asks a height gets it whatever its body measures.
- It is placed centred, 20 pt above the middle; one too tall for that is pulled down under the menu bar and kept 8 pt
  in from the sides and the bottom (`centred_origin`).

Use it for pages that read only at width, such as two documents side by side.

## Sizes the user gives

The viewer resizes like a window: a drag on a side, the bottom or a corner moves that edge (grip `GRIP` 8 pt, the top
edge `TOP_GRIP` 5 pt, corners `CORNER` 18 pt). The top-right corner holds the close button, so it resizes sideways only;
the title row still carries the island. Text rewraps and pictures, pages and PDFs refit while it moves.

The size is kept per file in `viewer-size.json` in the islands data folder (200 files, `viewer_size::KEEP`) and fitted
to the display it opens on next. For a page with a viewer meta, what it asked at the time of the drag is kept too
(`askedWidth`, `askedHeight`). The user's size wins while the page asks the same; a page that asks something new, or a
drag made before the page asked anything, opens at the page's size (`hand_size_stands`).

## Zoom

- Pinch, ⌘+ / ⌘− / ⌘0 (once the viewer has the keyboard after a click), and ⌘ with a two-finger scroll or a mouse
  wheel zoom about the pointer. Two fingers pan when zoomed. No click is needed before a pinch.
- The pinch is the viewer's own for every kind ("zoom in and zoom out by moving my fingers on the
  trackpad ... as much as I want"): each magnify event scales by `1 + magnification` (`zoom::pinch_step`) about the
  event's own point, within the range, as it comes; no steps, no spring back. Pictures and text: `PinchScroll`
  (AppKit's live magnify anchored at the pointer it tracks and stretched past the range only to spring back). PDF: the
  panel's `sendEvent:` hands the pinch to `pdf_magnify` before PDFKit (`viewer::pinch`; PDFKit's own went past the
  range and sprang back to 4× on the next layout). A page without `pinch=page`: `web_pinch` (WebKit's own pinch held a
  page between 1× and 3×); above the page zoom it magnifies about the fingers (`zoom::webkit_center` corrects
  WebKit's centre point, which is not the point that stays put), below it the page zoom itself goes down (it reflows,
  as ⌘−; a magnification under 1 left the rest of the view blank). A two-finger double-tap is still AppKit's,
  PDFKit's or WebKit's smart zoom.
- ⌘+ and ⌘− walk browser steps: 0.5, 0.67, 0.75, 0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3, 4, 5, 6, 8
  (`zoom::STEPS`).
- Markdown, text, PDF and HTML zoom from 0.5 to 8 (`zoom::MIN`, `zoom::MAX`). A picture zooms out to the whole
  picture, never below 0.1 (`PICTURE_FLOOR`), and in to 16× its own pixels or 16× its fit, whichever is more, at most
  512× its fit (`picture_range_native`, `PICTURE_OVER`, `PICTURE_CEIL`; A character sheet stayed too
  small). Its 100 % (one picture pixel on one screen pixel, `picture_native`, from the display's backing scale) is a
  stop for ⌘+ / ⌘− (it replaces a browser step within 10 % of it; past 8× the keys walk 10, 12, 16 … 512,
  `HIGH_STEPS`). A
  double-click on a picture zooms to its 100 % where clicked (2× when that is within a quarter of the fit) and back to
  the fit. In text, PDFs and pages a double-click selects a word.
- The picture is decoded at its own pixels (up to 48 MP, `picture_load_side`), so 100 % is sharp and past it the real
  pixels grow, as in Preview.
- Audio, video and Quick Look files do not zoom.
- The zoom is kept per file in `viewer-zoom.json` in the islands data folder (200 files, `zoom::KEEP`).

## Let a page take the pinch

By default a trackpad pinch magnifies the whole page (WebKit's magnification; the page gets no event) and ⌘+ / ⌘−
change its page zoom. A page that zooms something itself (a map, one panel of several) can take the pinch:

1. Add `pinch=page` to the viewer meta; the size keys stay optional:
   ```html
   <meta name="heimdall-viewer" content="width=1500, height=1000, pinch=page">
   ```
2. Define `window.heimdallPinch(e)` before the user can pinch:
   ```js
   let zoom = 1;
   window.heimdallPinch = (e) => {
     if (e.phase === "begin") return overMyPanel(e.x, e.y);   // true: this whole gesture is the page's
     if (e.phase === "change") setZoom(zoom *= e.scale, e.x, e.y);
     if (e.phase === "double-tap") { setZoom(zoom = 1); return true; }
   };
   ```
3. Check it with `--viewer-pinch-shots` (see [Check it](#check-it)).

```mermaid
flowchart LR
    B["begin event"] --> H{"hook returns true?"}
    H -- yes --> P["whole gesture to the page"]
    H -- "no, throws or no hook" --> W["WebKit magnifies the page"]
```

The contract (`model/page_pinch.rs`):

- For each magnify event the viewer calls the hook with `{phase, scale, x, y}`. A page without `pinch=page` is never
  called.
- `phase` is `"begin"`, `"change"`, `"end"` or `"double-tap"` (two fingers tapped twice).
- `scale` is that event's own factor, `1 + magnification`, never below 0.05 (`MIN_FACTOR`): multiply your zoom by it.
  Chromium gives a page the same factor per pinch update as a ctrl+wheel event (`exp(-deltaY / 100)`), so one handler
  zooms alike in both.
- `x`, `y` are the pointer in the page's CSS px (`clientX`, `clientY`).
- The answer to `"begin"` routes the whole gesture. Exactly `true` makes every event of it the page's, wherever the
  pointer goes. Anything else, a throw or no hook, and that gesture magnifies the whole page.
- A `"double-tap"` that does not return `true` gets the viewer's own smart zoom.
- The call is asynchronous. Until the page answers a begin, the viewer holds the gesture's events (at most 120,
  `MAX_HELD`, about a second), then hands them to the page as one change at the last point, or replays them to WebKit
  in order. Nothing is lost or doubled.
- A page's pinch never changes the page zoom, ⌘+ / ⌘− or the zoom kept per file.
- A page in a frame from another file origin cannot be called directly: the top page's hook passes the event on with
  `postMessage`.

## Send a choice back from a page

An HTML page in the viewer has `window.heimdall.send(action, value, label)`, defined before its scripts run; a
`heimdall-ready` event on `document` and `window` says it is there. A page may also call
`window.webkit.messageHandlers.heimdall.postMessage({action, value, label})`.

- Each message writes the response `{island: <viewer id>, kind: "report", action, value, label}`, which reaches the
  agent as a notice.
- `action: "save"` with `value: {file, data}` first writes `data` as pretty JSON to `file` beside the page (temp file
  and rename), when `file` is a bare `*.json` name of at most 128 characters: no folders, no hidden file, no `..`
  (`model/onesys.rs` `save_name_ok`). The response's value then carries `saved` (the path) or `refused`. A comparison
  page's picks persist this way.

### Refresh straight to the report's owner

A page's Refresh (`action` `refresh`, any case, or the CV tracker's `applications.refresh`) goes one of two ways
(`crates/app/src/islands/refresh.rs`; V10 request 1797299792697018000, 15 Dec: the busy owner rewrote the page in
27 s and the request stayed open about 13 minutes behind the relay).

- **Bound page.** `islands_view` with only `path` and `owner` (a T3 thread id) binds that exact canonical file's
  Refresh to that worker. It is accepted only for a task Heimdall started or a crewmate's current thread, confirmed a
  direct worker, and it writes nothing on the card: it works on a viewer already open and never opens, reloads, shows
  or focuses one. `owner: ""` removes it. The binding and each request live in the host's own store
  (`<data>/islands-report-refresh.json`), never in the page, the islands folder or a file name.
- A click on a bound page is recorded there, then the card's receipt turns `queued` at once. One dispatch per request
  checks the owner is still bound, active, direct, unheld and unarchived, then sends one message into its thread (a
  steer into a running turn, a turn of its own in an idle one; a crewmate only through `Crew::deliver_exact`, into
  that very body). Busy owners and running sub-jobs are not waited on. The page's own payload never reaches the owner.
- The message carries a one-use key and three exact shell lines that write the owner's receipt
  (`kind: refreshReceipt`) into `responses/`. The owner refreshes the file in place (the viewer reloads it, keeping
  its place), checks it, and writes `accepted`, then `done` or `failed`. A receipt with another key, for another
  request or card, or after the request ended changes nothing; the relay's `islands_view` acknowledgement of such a
  request is refused. The relay hears only context lines. A crewmate's history, `crew_status` and the Crew island
  keep only a summary of the message (request, report, path), never the key or the lines; the crew store drops the
  sent text once it is delivered.
- Owner gone: an owner found no longer there to take it before anything could have been sent (not Heimdall's task
  or no crewmate's current body, a nested worker, a retired crewmate, an archived crewmate body, gone from T3) hands
  the request to the relay once, with the line an unbound page gets; the relay acknowledges it as usual. Nothing is
  sent to another thread. A held task or a paused crewmate is respected: nothing is sent, the request fails, and the
  relay hears why. An archived task Heimdall started is reopened by the workers' archived resend and gets its one
  message, never repeated (its resend goes under a key of its own).
- Duplicates: every send of a request is the same operation (`report-refresh:<island>:<request>`, the workers'
  operation record and T3's `clientRequestId`; a crewmate's `crew-send:<row>`). An unknown outcome is tried again
  under it, at most twice and only while the owner is as it was, then left open, never failed; a restart resumes only
  requests whose send may not have happened. Only a definite refusal of a first try or the owner's `failed` ends one
  as failed. Once a send may have gone, a rebind, unbind, retargeted file, refused repeat or changed owner leaves it
  open until its owner answers or it expires: no click can start a second request meanwhile.
- Expiry: with no word from its owner a request closes after 10 minutes (sent, or its send unknown), 30 minutes while
  held behind the owner's background work, or 30 minutes after the owner's `accepted`. The card shows `failed`, the
  relay hears it as context, a late receipt is ignored, and nothing is sent again; the next click is a new request.
  The host's own timer does this, sleeping until the next deadline; nothing polls the relay or T3.
- **Unbound page.** The relay gets the line it always did and acknowledges with `islands_view` `request` and
  `status`.
- What T3 allows (T3 Code read 15 Dec): a send steers a running turn and starts a turn at once in an idle thread,
  even while that session's background agents or commands run. T3 refuses that only when the turn needs a fresh
  provider session or another provider (the thread was moved); the workers then hold the message until that work ends
  (`Held`, or a hold after the send), and the request expires meanwhile. An archived thread takes no message, and a run
  waiting on a question takes no steer.
- Tests: `cargo test -p app islands::refresh_tests`, `cargo test -p t3 --test tasks crew_exact_delivery`.

## Proposed actions and the drag handle

- `actions` (or `--action`) are buttons on top of the open viewer, at most three a row, the first one white. A click
  asks "Sure?" first ("Later" goes at once), then writes `{island, kind: "button", action}` and shows the choice for
  1.6 s; the buttons stay for another choice.
- An open viewer of a file that exists shows the file's Finder icon in its title row. Dragged, it is a real file drag
  into chats, Mail, Finder or browser uploads; clicked, the file goes on the clipboard (a green check for 1.2 s).
- An HTML page goes as one self-contained copy named after the report (bug note 2026-11-21T17-14-13): styles,
  scripts, pictures, fonts, media and the data its scripts load are inlined when it is copied (`model/share.rs`: 48 MB
  a file `MAX_ASSET`, 96 MB in all `MAX_TOTAL`; what is bigger stays a reference and is logged), in a fresh folder
  under `$TMPDIR/FloatingIslands-shares`; copies older than a day (`KEEP`) are swept.
- It is made off the main thread: a click before it is done copies when it is (the icon pulses; a copy he made
  meanwhile is left alone), a drag starts at the first move after it is, and a drag let go earlier copies nothing.
  One document's scripts and data make at most 5,000 file lookups (`MAX_LOOKUPS`).
- The copy leaves the Mac, so it carries less than a local page may read (`model/share_bounds.rs`):
  - Not bundled (the page's file goes alone): a page in the home folder, the workspace or a folder directly in either, the
    disk's and system roots, `Library` or an app's data folder, a hidden folder of the home.
  - Scripts, documents and data: from a report's own folder and the sidecar folders beside it (`../data/`,
    `../assets/`). In a folder that holds many things (`Assistant/Research`, `Projects/<name>`, a `lab`, a checkout)
    only the page's own by name (`<page>-data.json`, `<page>_files/`; scripts also from `assets`, `js`, `lib`,
    `vendor`; a page shown in a frame also). Never through a symlink out of the page's folder.
  - Pictures, audio and video: from the page's folder and its project (`Projects/<name>`). Styles and fonts: from the
    whole workspace.
  - Never inlined: hidden files, names that say secret (`secrets/`, `credentials`, `connection.json`, `remote.json`;
    `key`, `token`, `auth` in a script's, data's or document's name), text that holds a credential, files of the
    wrong kind for their element.

## Check it

The harness flags exist only in the lab build of the helper:

```
nice -n 19 cargo build --release -p islands --features lab -j 2
```

- `FloatingIslands --viewer-shots <out> islands/lab/fixtures`: offscreen renders of every kind at real size, no window
  shown and no lab folder needed. It includes `html-asks-wide` (fixture `wide.html`), the report bridge (fixture
  `report-bridge.html`, `viewer-bridge` lines), a live-refresh check (`viewer-refresh` lines) and the paint check
  (`viewer-paint` lines, a hidden page the lab shows later by a DOM change among them, and `paint-blank.png`,
  [lab/viewer-paint-1215](../lab/viewer-paint-1215/README.md)) in `report.txt`. The run sets its own trust: `<out>/trusted`
  is its one report folder (bridge and load pages), `<out>/untrusted` is under none (`viewer-lab` lines), so `<out>`
  must not sit in a tmp, Temp or Downloads folder.
  `VIEWER_SHOTS_PAGE=/abs/page.html` adds one real page as `viewer-page.png`. Zoomed cases: `image-100`, `image-300`
  (with the pinch anchor checked: `anchor-drift` of a point off the middle, and AppKit against `zoom::anchored_origin`),
  `html-zoom-150` (⌘+), `html-pinch-200`, `html-pinch-050`, `html-pinch-800` and `image-1600`. `VIEWER_SHOTS_IMAGE=/abs/picture.png` adds a big picture at its fit, 100 %
  and 300 % (`big-*`; `lab/viewer-zoom-1124/make_sheet.py` makes a 2400 × 3400 test sheet). Run it with
  `FLOATING_ISLANDS_DIR` set to a lab folder: the zoom cases write `viewer-zoom.json`.
- `FLOATING_ISLANDS_DIR=<lab dir> FloatingIslands --viewer-pinch-shots <out> <page.html> <sequences.json>`: magnify
  gestures made in code go through the real web view; `islands/lab/pinch_parity.py` compares each step against the same
  page in Chromium. It also checks that a page with no meta, a throwing hook or no hook still magnifies whole.
- `islands/lab/viewer_real.sh <out>`: the fixtures through `islands view` in real windows, each captured alone.
- `islands/lab/share_check.sh <out>`: the drag handle's copy and a real drag session, offscreen.
- `cargo test -p islands --test viewer --test viewer_size --test page_pinch --test zoom --test share --test share_selfcontained`: the viewer,
  size, pinch routing, zoom and share models.
- `cargo test -p islands --test viewer_gestures` (`ONLY=picture|page|pdf|markdown`): a real island panel, ordered in
  far off every screen at alpha 0 and never key, gets trackpad magnify events made as the window server makes them
  (CGEvent fields 51 for the window and the window location) through its own `sendEvent:`; per kind it checks the
  first change zooms, every change moves the zoom (none held, none jumps), the range is reached both ways, the point
  under the fingers stays put and a layout keeps the zoom. A window never ordered in drops gestures in `sendEvent:`.
  The real trackpad, cursor and screen are never touched.

## See also

- [islands-capabilities.md](islands-capabilities.md): job islands, `islands_put` fields and parts
- [one-system.md](one-system.md): the plan lists and the job reports that open in the viewer
- [settings.md](settings.md): `islands_display` and the other island settings
- [islands/README.md](../islands/README.md): the islands helper, its files and CLI
- [islands/docs/model-html.md](../islands/docs/model-html.md): HTML drawn inside a job island (not the viewer)
