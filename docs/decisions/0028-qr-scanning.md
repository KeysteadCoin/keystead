# 0028 — QR scanning

Date: 2026-10-15 · Status: accepted and built (owner: "go with your recommendations"). Roadmap phase 2.

## Decisions

1. **Two ways in, one reader in Rust.**
   - **From a picture, on every platform:** choose an image file or paste a screenshot (Ctrl+V).
   - **With the camera, on Windows and macOS:** `getUserMedia` in the web view.
   - **The reading happens in Rust:** the web view only turns the picture into greyscale pixels, scaled to at most **480 px** a side (camera frames to 400 px, about 3 a second while scanning).
   - Rust reads the code with **`rxing`** 0.9.3, the Rust port of ZXing (Apache-2.0), using its port of the **zxing-cpp QR reader** (`qrcode::cpp_port::QrReader`; see "Reader change" below). Only its QR decoding and text-encoding features are on; its image features are off, so no image library is added. It is the one new dependency.
   - **Reads are bounded** (worst case about 6 s of one core, see "Reader change"):
     - one at a time, on a background thread; a frame arriving during a read is skipped, not queued;
     - a panic inside the reader becomes a plain error.
   - **Raw bytes:** pixels cross IPC as raw bytes, with the size in headers, not as a JSON array.
2. **What a code says is hostile input.**
   - It is capped at 2,000 characters.
   - It must be a Keystead address or a `keystead:` payment link, checked exactly like pasted text (address checksum and network; the ADR 0023 parser). Upper-case addresses, which QR codes often use, are accepted; mixed case is not.
   - Anything else is refused **without repeating what the code said**: "This QR code is not a Keystead address or payment link."
   - A scan only fills the Send form; the review and every safety rule still apply.
3. **Camera privacy.**
   - The camera is on only while the "Scan a QR code" panel is open, with a visible "Camera on".
   - It stops when a code is found, on Close, when the panel goes away (switching tab, locking the wallet) and when the window is hidden.
   - Frames are never stored and never leave the computer.
4. **Platforms.**
   - **Windows:** WebView2 shows its own permission prompt.
   - **macOS:** `src-tauri/Info.plist` adds `NSCameraUsageDescription`, and `Entitlements.plist` adds `com.apple.security.device.camera` for signed builds. ⚠ **This is untested:** no Mac was available. Check it on the first macOS build; a known symptom of a missing entitlement is `getUserMedia` never answering.
   - **Linux:** WebKitGTK has camera support off by default, and enabling it needs changes in Tauri's web-view layer. The camera button is hidden there; the picture option works.
   - No content-security-policy change was needed: pictures are read through `createImageBitmap`, not `blob:` URLs.

## Why `rxing`, and why such small frames

The independent review found that `rqrr`'s search for the code's corner patterns grows steeply on a picture crafted to be full of fake corners. The worst-case test picture is a lattice of finder-pattern look-alikes. Measured times (release build):

| Frame side | `rqrr` | `rxing` |
|---|---|---|
| 320 px | 14 s | 0.16 s |
| 400 px | — | 0.7 s |
| 480 px | over 165 s | 1.9 s |
| 640 px | — | 11 s |
| 800 px | — | 41 s |

No library was bounded at full size. At the 480 px cap, `rxing`'s worst case is about 2 s of one core, after which the answer is "no code found". Normal codes, upper-case codes and random noise take milliseconds, and a small code (2 pixels per module) inside a 480 px screenshot is still read.

**The cost:** a tiny code in a large screenshot may need cropping, and the message says so.

**If full-size pictures are ever needed:** run the reader in a separate helper process with a hard time limit. Not built now.

## Reader change (2026-10-15)

**Found while building ADR 0030:** a test of the app's own payment-link codes failed about 1 run in 10.

**Cause:** rxing's older `QRCodeReader` misses about **3% of perfectly drawn codes**. The rate was measured over about 4,000 random codes, at every version and error-correction level. The codes are valid: the same reader decodes them when told the picture is only the code. Its step that locates the code within a picture fails, so a screenshot of an affected payment link fails every time.

**Fix:** rxing's port of the zxing-cpp reader read **all** of them, in the same features with no new dependency. It is now the reader.

**The cost is a slower worst case.** Measured in a release build, on one core:

| Crafted picture | Old reader at 480 px | New reader at 480 px | New reader at 400 px (camera) |
|---|---|---|---|
| Fake-corner lattice | 1.8 s | 4.5 s | 3.1 s |
| Packed fake corners | 0.65 s | 5.7 s | 3.9 s |
| Stripes in the corner pattern's 1:1:3:1:1 ratio | 6 ms | 6.2 s | 4.2 s |
| Normal codes, noise, many small codes | milliseconds | milliseconds | milliseconds |

**Why this is accepted:** reading every real code matters more than the speed of a picture built to be slow.
- Scans still run one at a time on a background thread, and frames arriving meanwhile are skipped, so a crafted picture can only slow its own scan to a few seconds.
- The size caps are unchanged: smaller caps would cost small codes in screenshots.

**New tests:**
- 600 reads of random addresses and payment links at 2 and 3 pixels per module, all of which must succeed;
- the three crafted pictures, each with a time limit.

## Independent review (all findings fixed)

- **The camera could outlive the panel:**
  - a permission prompt answered after Close or a tab switch;
  - a double click starting two cameras.
  
  Now a session counter discards a late start (turning its camera straight off) and late results, and the button is disabled while starting.
- **Crafted pictures could pin a core for minutes:** fixed by the library and the size cap above.
- **Reader panics** are caught.
- **Scanning a plain address after a payment link** now clears the link's amount and note.
- **A read finishing after Close** no longer fills the form.

## Tests

- **Rust:** QR codes generated with the existing `qrcode` crate, drawn as frames and read back:
  - addresses (also upper case; mixed case refused), payment links, a quarter turn, grey and speckled images;
  - **the crafted worst-case frame at the cap, with a time limit**;
  - a frame arriving during a read being skipped;
  - a non-Keystead code refused without echo, and another network refused;
  - empty and random frames giving "no code yet";
  - oversized or mismatched frames refused, and over-long text refused.
- **UI smoke tests** (camera and canvas stood in for):
  - a picture filling Send while review still applies;
  - "no code found";
  - the camera turning on only while scanning, and off when closed, when a code is found and when the window is hidden;
  - a camera that finishes starting after Close being turned off, with no second start while starting;
  - a plain address clearing an earlier link's amount and note.
- **By hand, still to do:** a real camera on Windows, and the macOS build.

## Effect on existing data

None. No consensus change.
