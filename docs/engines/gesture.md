# Hand Gesture Engine Adapter (`gesture`)

Personal builds only. Public 0.2.5 has no camera input or hand tracking. Installing a package cannot enable it.

- Capability key: `gesture` (`heimdall_engines::Capability::Gesture`)
- Settings item ID: `engine.gesture`
- Registered builtin ID: `native-gesture` (`gaze::BUILTIN_GESTURE_ID`, registered by `app`)
- Live boundaries: `crates/gaze/src/hands/engine_pkg.rs` and `crates/gaze/src/hands/mod.rs` (`Looker::frame_with_cancel`, `Port::run` on the dedicated `heimdall-hands` thread).
- Minimal offline author fixture: `lab/engines-v1/gesture/` (`manifest.json`, `bin/engine`, `fixture.json`).

## Request fields (`type: "request"`)

Sent only when the session is unlocked, the room is lit (`luminance >= DARK_BELOW`), Apple Vision hand detection succeeded, and an approved external gesture package is active:

```json
{
  "host_ns": 2000000000,
  "frame_size": [1920.0, 1080.0],
  "luminance": 0.5,
  "scroll_hold": false,
  "armed": false,
  "hands": [
    {
      "side": "left",
      "presence": 0.95,
      "joints": [[1100.0, 620.0, 0.95], "...21 joints total"]
    }
  ],
  "faces": [[720.0, 300.0, 260.0, 260.0]]
}
```

- `hands`: up to 2 hands; each has `side` (`"left" | "right" | "unknown"`), finite `presence` in `0.0..=1.0`, and 21 `[x, y, confidence]` joints in full-frame pixels.
- `faces`: up to 16 fresh `[x, y, w, h]` face boxes within `FACE_KEEP` (3 s).

Privacy boundary: raw camera pixels, keystrokes, `input_ns` timestamps, window titles, and file paths are never sent.

## Result fields (`type: "result"`)

```json
{
  "events": [
    { "kind": "armed", "confidence": 0.92 },
    { "kind": "scroll", "delta_palms": 0.25, "confidence": 0.91 },
    { "kind": "glide", "vel_palms_s": 1.8, "confidence": 0.89 },
    { "kind": "space", "toward": "right", "confidence": 0.96 },
    { "kind": "pinch_down", "confidence": 0.95 },
    { "kind": "click", "confidence": 0.93 },
    { "kind": "pinch_cancel", "confidence": 1.0 },
    { "kind": "disarmed", "confidence": 1.0 }
  ]
}
```

Validation rules:
- `events` array has at most 8 events per frame.
- Every event has a known `kind` and finite `confidence` in `0.0..=1.0`.
- `scroll.delta_palms` is finite with `|delta_palms| <= 4.0`.
- `glide.vel_palms_s` is finite with `|vel_palms_s| <= 10.0`.
- `space.toward` is `"left"` or `"right"`.

## Host safety gates (no accidental gestures)

All external gesture outputs pass through `ExternalGuard` in the host before reaching the app:
- Locked/asleep sessions never call the external package and disarm immediately.
- Keyboard/mouse activity (`INPUT_QUIET = 1000 ms`, or any input after arming) disarms and blocks arming or action events.
- Dark frames (`luminance < DARK_BELOW`), empty hands, and stale responses (`finished - captured >= DISARM_AFTER = 300 ms`) never arm or emit actions.
- Arming and action events (`scroll`, `glide`, `space`, `pinch_down`, `click`) require `confidence >= 0.5` (`pose::ARM_CONFIDENCE`) and an active armed gate; disarmed action attempts are dropped.
- Pinch coherence is enforced: duplicate `pinch_down` is ignored, `click` requires an open pinch, and any disarm while pinched emits `PinchCancel` before `Disarmed`.
- Switching between native and external engines disarms the outgoing state cleanly so no armed or pinched state leaks across.

## Builtin profiles (`builtin: "native-gesture"`)

A first-party profile manifest may replace `executable` with `"builtin": "native-gesture"` and local `defaults`:
- `scroll_mode`: `"stroke"` or `"hold"` (or boolean `scroll_hold`).

`legacy` leaves `Motions` and `Setup::scroll_hold` unchanged.

## Cancellation and fail-closed recovery

- Detaching hands or stopping the camera sets `!alive()`, cancelling in-flight external requests with zero emitted events, no fallback, and no invalidation.
- Malformed or out-of-range outputs call `heimdall_engines::invalidate(Gesture, "invalid gesture output")` and fail closed (suppressing the frame and disarming any active external state, never falling back mid-frame to trigger an accidental native gesture).
