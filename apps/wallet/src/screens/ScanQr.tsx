// "Scan a QR code": with the camera, or from a picture (a file or a pasted
// screenshot). The code is read in Rust and checked like pasted text; it
// only fills the Send form (or, for a chat invite, the invite field). The
// camera is on only while this is open.
import { useEffect, useRef, useState, type ClipboardEvent } from "react";
import { api, errorText, type LinkRequest } from "../api";
import { ErrorNote } from "../components";
import { useMessages } from "../i18n";
import { cameraOffered, pictureToFrame, videoToFrame, type Frame } from "../qrPixels";

/** How often a camera frame is read: enough to feel instant, not more. */
const FRAME_EVERY_MS = 333;

export function ScanQr<T = LinkRequest>({
  onResult,
  onClose,
  read,
  intro,
}: {
  onResult: (result: T) => void;
  onClose: () => void;
  /** Reads one frame in Rust (default: an address or payment link). */
  read?: (frame: Frame) => Promise<T | null>;
  intro?: string;
}) {
  const t = useMessages().tools.scanQr;
  const reader = read ?? (api.scanQr as unknown as (frame: Frame) => Promise<T | null>);
  const panel = useRef<HTMLElement>(null);
  const video = useRef<HTMLVideoElement>(null);
  const stream = useRef<MediaStream | null>(null);
  const timer = useRef<number | null>(null);
  const reading = useRef(false);
  /** False once the panel is gone: nothing may start or report after. */
  const live = useRef(true);
  /**
   * Bumped on every start and stop. A camera that finishes starting, or a
   * read that finishes, after a newer start or stop is discarded (and a
   * late camera is turned straight off).
   */
  const session = useRef(0);
  const [cameraOn, setCameraOn] = useState(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  function stopCamera() {
    session.current += 1;
    if (timer.current !== null) window.clearInterval(timer.current);
    timer.current = null;
    stream.current?.getTracks().forEach((track) => track.stop());
    stream.current = null;
    setCameraOn(false);
  }

  // The camera never outlives this panel: leaving it, switching tab,
  // locking the wallet or hiding the window all turn it off.
  useEffect(() => {
    live.current = true;
    // Focused, so a pasted screenshot arrives here.
    panel.current?.focus();
    const hidden = () => {
      if (document.hidden) stopCamera();
    };
    document.addEventListener("visibilitychange", hidden);
    return () => {
      live.current = false;
      document.removeEventListener("visibilitychange", hidden);
      stopCamera();
    };
  }, []);

  function found(request: T) {
    stopCamera();
    onResult(request);
  }

  async function startCamera() {
    if (starting || stream.current) return;
    setError(null);
    setStarting(true);
    const mine = ++session.current;
    try {
      const media = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: "environment" },
        audio: false,
      });
      if (mine !== session.current || !live.current) {
        // Closed (or restarted) while the permission prompt was up.
        media.getTracks().forEach((track) => track.stop());
        return;
      }
      stream.current = media;
      setCameraOn(true);
      if (video.current) {
        video.current.srcObject = media;
        await video.current.play();
      }
      if (mine !== session.current) return;
      timer.current = window.setInterval(() => void readFrame(mine), FRAME_EVERY_MS);
    } catch (err) {
      if (mine !== session.current) return;
      stopCamera();
      setError(
        err instanceof DOMException && err.name === "NotAllowedError"
          ? t.cameraNotAllowed
          : t.cameraFailed,
      );
    } finally {
      if (live.current) setStarting(false);
    }
  }

  async function readFrame(mine: number) {
    // One frame at a time: never queue reads behind a slow one.
    if (reading.current || !video.current || mine !== session.current) return;
    const frame = videoToFrame(video.current);
    if (!frame) return;
    reading.current = true;
    try {
      const request = await reader(frame);
      // Closed or stopped while this frame was being read: drop it.
      if (mine !== session.current || !live.current) return;
      if (request) found(request);
    } catch (err) {
      if (mine !== session.current || !live.current) return;
      // A code was read but is not usable: say so and stop looking.
      stopCamera();
      setError(errorText(err));
    } finally {
      reading.current = false;
    }
  }

  async function readPicture(picture: Blob) {
    if (busy) return;
    setError(null);
    setBusy(true);
    try {
      const frame = await pictureToFrame(picture);
      const request = frame ? await reader(frame) : null;
      if (!live.current) return;
      if (request) found(request);
      else
        setError(t.noCodeFound);
    } catch (err) {
      if (live.current) setError(errorText(err));
    }
    if (live.current) setBusy(false);
  }
  function pasted(e: ClipboardEvent<HTMLElement>) {
    const item = [...e.clipboardData.items].find((i) => i.type.startsWith("image/"));
    const picture = item?.getAsFile();
    if (picture) {
      e.preventDefault();
      void readPicture(picture);
    }
  }

  return (
    <section
      ref={panel}
      tabIndex={-1}
      className="card narrow"
      aria-labelledby="scan-heading"
      onPaste={pasted}
    >
      <h2 id="scan-heading">{t.heading}</h2>
      <p>{intro ?? t.paymentIntro}</p>
      {cameraOffered() && !cameraOn && (
        <button className="primary" type="button" onClick={startCamera} disabled={starting}>
          {starting ? t.startingCamera : t.useCamera}
        </button>
      )}
      {cameraOn && (
        <p className="state state-on" role="status">
          {t.cameraOn}
        </p>
      )}
      <video
        ref={video}
        muted
        playsInline
        aria-label={t.cameraView}
        hidden={!cameraOn}
        style={{ width: "100%", maxHeight: "50vh" }}
      />
      <label className="field">
        <span className="field-label">{t.choosePicture}</span>
        <input
          type="file"
          accept="image/*"
          disabled={busy}
          onChange={(e) => {
            const picture = e.target.files?.[0];
            e.target.value = "";
            if (picture) void readPicture(picture);
          }}
        />
        <span className="field-hint">{t.pasteHint}</span>
      </label>
      <ErrorNote message={error} />
      <button
        type="button"
        onClick={() => {
          stopCamera();
          onClose();
        }}
      >
        {t.close}
      </button>
    </section>
  );
}
