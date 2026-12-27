# Provider icons

Menu-row images for Inference Engine ▸ API Providers: 16×16 pt, `name.png` (16 px) and `name@2x.png` (32 px), black on transparent.

| File | Mark | Source (fetched 2026-10-18) |
|---|---|---|
| `anthropic.png`, `anthropic@2x.png` | Anthropic mark (A\\) | https://www.anthropic.com — the inline SVG of the site's mark, `viewBox="0 0 46 32"`: the stroke `M32.73 0H25.7846L38.4499 32H45.3953L32.73 0Z` and the A `M12.6653 0L0 32H7.08167L9.67193 25.28H22.9219L25.5122 32H32.5939L19.9286 0H12.6653ZM11.9626 19.3371L16.2969 8.09143L20.6313 19.3371H11.9626Z` (both `currentColor`). |
| `opencode.png`, `opencode@2x.png` | OpenCode mark | https://opencode.ai/favicon.svg — the frame path `M384 416H128V96H384V416ZM320 160H192V352H320V160Z` (white) and the block `M320 224V352H192V224H320Z` (`#5A5858`), without the favicon's `#131010` square. The same geometry is the mark in OpenCode's brand assets (`packages/console/app/src/asset/brand/opencode-logo-*-square.svg` in github.com/anomalyco/opencode). |

The shapes are the source vectors, unedited: the mark was cropped to its own bounds (256 × 320 units), rasterised by exact pixel coverage and centred on the 16-pt canvas. It is 12.5 pt tall, so at 2× each 64-unit stroke is exactly 5 px and every edge lands on a pixel; a taller mark would outweigh the outline SF Symbols beside it. The block keeps the favicon's two tones as 30 % opacity, the grey's position between the favicon's ground and its white frame ((90 − 19) / (255 − 19)).

Template, not colour: the mark sits in a column of monochrome SF Symbols, and as a template it turns white on the highlighted row and follows light and dark mode.

Loading: build one `NSImage` of size 16×16 containing both bitmaps (or load the @2x file and `setSize(16, 16)`), then call `setTemplate(true)`. `NSImage(contentsOfFile:)` on the 1x path does not pick up the @2x file by itself.

Anthropic: the same treatment, the paths unedited and filled even-odd (the A's counter stays open). The mark is wide (45.4 × 32 units), so it is sized by width: 14 pt wide, 9.9 pt tall, centred, its baseline on a pixel edge; at that size its strokes match the OpenCode mark's weight. Rasterised by 24 × 24 supersampling per pixel.

| `openai.png`, `openai@2x.png` | OpenAI / ChatGPT mark (the blossom) | ChatGPT for macOS 26.917.71314 (`/Applications/ChatGPT.app/Contents/Resources/chatgptTemplate@2x.png`, the app's own 18 × 18 pt menu-bar template), copied 2026-10-22. |

ChatGPT: the app's own template bitmap, not redrawn: cropped to the mark's bounds (34 × 34 px of the 36 px canvas), resampled (Lanczos) to 14 pt (28 px at 2×, 14 px at 1×) to match the other marks' weight and centred on the 16-pt canvas, black on transparent, alpha kept. Used for the ChatGPT provider (Add Provider ▸ Subscription, Providers, its models and the sign-in panel).

## Grok, Gemini and Antigravity (added 2026-12-04, pub1204/picker)

Toby, 4 Dec 09:41: "there is no logo for Grok and there is no logo for Gemini." Each mark is its owner's source vector,
unedited, rasterised by `sources/marks.py` (exact nonzero coverage at 24 × 24 samples per pixel, cropped to the mark's
bounds, centred on the 16-pt canvas, black on transparent, used as a template like the others). The source files are
kept in `sources/`.

| File | Mark | Source | Size |
|---|---|---|---|
| `grok.png`, `grok@2x.png` | xAI's Grok mark (the circle with the slash) | T3 Code's own provider icon for the `grok` driver: the two paths of `icon.paths` in `apps/server/dist/client/assets/utils-BRWZdN09.js` inside `/Applications/T3 Code (Beta).app/Contents/Resources/app.asar` (T3 Code Beta, read 2026-12-04), `viewBox 0 0 24 24`. Kept as `sources/grok-t3code.svg`. | 13.5 pt, by its longer side |
| `gemini.png`, `gemini@2x.png` | Google's Gemini sparkle | https://www.gstatic.com/lamda/images/gemini_sparkle_v002_d4735304ff6292a690345.svg (the sparkle gemini.google.com serves), fetched 2026-12-04; its gradient fill dropped, the shape alone. Kept as `sources/gemini-sparkle-gstatic.svg`. T3 Code ships the same sparkle as a colour PNG (`assets/gemini-CqipjzaR.png`), not used. | 14 pt |
| `antigravity.png`, `antigravity@2x.png` | Google Antigravity's icon (the arch) | The one-colour icon of Antigravity's press kit: https://antigravity.google/assets/image/brand/antigravity-icon__one-color.svg, linked from https://antigravity.google/press, fetched 2026-12-04. Kept as `sources/antigravity-icon-one-color.svg`. T3 Code draws the same arch (a colour PNG) for its `antigravity` driver. | 14 pt |

Where they show: each T3 harness's row in Agent and Model and Background Tasks ▸ Model (`background_picker::driver_mark`):
Grok's for the `grok` driver, Antigravity's for the `antigravity` driver (T3 names that provider "Antigravity", and T3
Code's own picker shows the arch there), Gemini's for Gemini models where a model's family mark is drawn
(`t3native_menu::model_mark`). A Custom endpoint's group has no brand mark: the `server.rack` symbol.

### Brand-use terms (read 2026-12-04; a licence check is still needed before any public release)

- **xAI (Grok)**: https://x.ai/legal/brand-guidelines refused automated reads (HTTP 403); a search summary of that page
  quotes "Use our Marks only to accurately refer to us or our services" and "Logo files must be used as downloaded, with
  no changes". Not read first-hand. A monochrome template at 16 pt may count as a change; no official download was
  found. Before release: read the page in a browser, or ask xAI.
- **Google (Gemini)**: Google's partner branding guidelines
  (https://partnermarketinghub.withgoogle.com/brands/google/branding-guidelines/how-to-show-googles-brand/) say "you
  should never use Google's logo to imply Google's endorsement or unofficial involvement" and not to modify it; the
  Google APIs terms (https://developers.google.com/terms, 6(c)) need Google's prior written approval for anything
  suggesting partnership or endorsement. No Gemini-specific rule for third-party apps was found. Naming "Gemini" is
  likely fine; showing the sparkle likely needs Google's approval.
- **Google (Antigravity)**: the press page offers the icon in full colour, one colour and white (PNG, SVG). Its "Press
  Guidelines" did not load for an automated read. Not read.

Until that check, the three marks are fine for Toby's own build; the public edition should ship them only after the
check passes (or fall back to the `network` symbol by dropping their three arms in `menu::provider_image`).

Muse Code (21 Dec 2026) — all three paths from the muse provider icon in /Applications/T3 Code (Beta).app/Contents/Resources/app.asar, viewBox 0 0 287.56 191. Monochrome menu templates generated with python3 sources/marks.py svg sources/muse-t3code.svg 14 muse.

T3 Code (24 Dec 2026) — `t3code@2x.png` (64 × 64 px full-colour app icon) extracted from `/Applications/T3 Code (Beta).app/Contents/Resources/icon.icns` via `sips -s format png -z 64 64` for the Setup Wizard's Connect T3 Code step.
