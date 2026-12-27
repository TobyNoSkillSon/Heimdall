# Eye Tracking Engine Adapter (`gaze`)

- Capability key: `gaze` (`heimdall_engines::Capability::Gaze`)
- Settings item ID: `engine.gaze`
- Registered builtin ID: `native-gaze` (`gaze::BUILTIN_GAZE_ID`, registered by `app`)
- Live boundaries: `crates/gaze/src/engine_pkg.rs`, `recorder.rs` (`Worker::run` live estimation, placement, guided calibration, and dynamic switch isolation), and `mac.rs` (`VisionEstimator` in-place native/personalized model selection).
- Minimal offline author fixture: `lab/engines-v1/gaze/` (`manifest.json`, `bin/engine`, `fixture.json`).

## Request fields (`type: "request"`)

Sent on live frames only when Camera ▸ Eye Tracking is on, the frame is not in a gap (not dark, face present, eyes open), and an approved external gaze package is active:

These are Apple Vision landmark features. While an external package is active the in-process estimator holds the `vision` (landmarks only) choice, so no native gaze network is loaded or run; switching back to `legacy` or a builtin profile reloads that model.

```json
{
  "host_ns": 1000000000,
  "frame_size": [1920, 1080],
  "luminance": 0.45,
  "face_confidence": 0.95,
  "head": [0.05, -0.05, 0.0],
  "face": [0.5, 0.48, 0.18, 0.24],
  "origin_cm": [0.0, -2.0, 58.0],
  "pupils": [0.02, -0.02, 0.02, -0.02],
  "openness": [0.24, 0.24],
  "landmarks": [[0.45, 0.44], [0.55, 0.44]],
  "displays": [
    { "id": 1, "frame": [0.0, 0.0, 1728.0, 1117.0], "builtin": true }
  ],
  "calibrating": false
}
```

Privacy boundary: raw camera pixels (`CVPixelBuffer` / BGRA), archive paths, click history, and personal identifiers are never sent. `landmarks` is bounded to 64 normalized points and `displays` to 16 active displays.

## Result fields (`type: "result"`)

External gaze packages support three modes, covering both full calibrated replacements and personalized model-point replacements:

1. Calibrated screen coordinates (`"mode": "calibrated"`):
   ```json
   {
     "mode": "calibrated",
     "display": 1,
     "point": [0.52, 0.34],
     "radius_pt": 120.0,
     "confidence": 0.88,
     "model_point": [0.51, 0.36]
   }
   ```
   - `display` (`u32`): must match an active display in the request's `displays`.
   - `point` (`[f64; 2]`): finite normalized display coordinates in `[-0.25, 1.25]`.
   - `radius_pt` (`f64`): finite in `(0.0, 5000.0]`, clamped up to `calibrate::MIN_RADIUS_PT` (100 pt) so an engine cannot spoof an artificially tiny targeting radius.
   - `confidence` (`f64`): finite in `0.0..=1.0`.
   - `model_point` (`[f32; 2]`, optional): finite in `[-2.0, 2.0]`.

2. Personalized model-point replacement (`"mode": "model_point"`):
   ```json
   {
     "mode": "model_point",
     "model_point": [0.48, 0.41],
     "confidence": 0.91
   }
   ```
   - Injects `model_point` (`[-2.0, 2.0]`) into `Measurement::model` and routes placement and guided/click calibration through Heimdall's `Calibrator` under an isolated calibration slot (`engine:pkg:<manifest id>`).

3. Explicit unplaced (`"mode": "unplaced"` or `{"placed": false}`):
   - Claims no screen point and clears the live gaze marker (`on_point(None)`).

## Builtin profiles (`builtin: "native-gaze"`)

A first-party profile manifest may replace `executable` with `"builtin": "native-gaze"` and local `defaults` to pick native or personalized Core ML models in place without copying weights:
- `model` (optional string): one of `auto`, `unigaze-toby6`, `unigaze-toby5`, `mpiifacegaze+unigaze-toby5`, `mpiifacegaze+unigaze-toby`, `mpiifacegaze-toby2+unigaze`, `mpiifacegaze-toby`, `mpiifacegaze`, `blazegaze`, or `vision` (landmarks only).
- `calibration_slot` (optional string, 1..=64 safe ASCII `[a-z0-9._-]`): isolates calibrations for that profile without disturbing legacy slots.

`legacy` preserves existing marker-file selection and existing calibration store keys unchanged.

## Safety, cancellation, and fail-closed recovery

- Turning Eye Tracking off or stopping the camera cancels in-flight external requests without invalidating or falling back.
- Malformed, non-finite, out-of-range, or unknown-display outputs call `heimdall_engines::invalidate(Gaze, "invalid gaze output")` and fail closed on that frame (`marker.reset()`, `on_point(None)`), ensuring gaze-aimed gestures never target bogus coordinates.
- Switching gaze engines mid-calibration drops the in-flight guided calibration run so dots from different engines never mix, and reloads the new provider's calibration slot cleanly.
