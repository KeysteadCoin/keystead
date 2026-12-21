// Turns a picture or a camera frame into small greyscale pixels for the
// Rust QR reader (ADR 0028). Nothing here reads the code itself, and no
// frame is kept or sent anywhere but the wallet's own Rust side.

/** A greyscale frame: one byte per pixel, rows top to bottom. */
export type Frame = { width: number; height: number; pixels: Uint8Array };

/**
 * Rust refuses anything larger (MAX_SCAN_SIDE). Kept small on purpose: a
 * crafted picture's reading cost grows steeply with size (ADR 0028).
 */
export const MAX_SIDE = 480;
/** Camera frames are scaled to this: plenty for a QR code held up to it. */
const CAMERA_SIDE = 400;

function fit(width: number, height: number, max: number): [number, number] {
  const scale = Math.min(1, max / Math.max(width, height));
  return [Math.max(1, Math.round(width * scale)), Math.max(1, Math.round(height * scale))];
}

function toGrey(source: CanvasImageSource, width: number, height: number, max: number): Frame | null {
  const [w, h] = fit(width, height, max);
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  if (!context) return null;
  context.drawImage(source, 0, 0, w, h);
  const rgba = context.getImageData(0, 0, w, h).data;
  const pixels = new Uint8Array(w * h);
  for (let i = 0; i < pixels.length; i++) {
    // Luma (ITU-R BT.601), in integers.
    pixels[i] = (rgba[i * 4] * 299 + rgba[i * 4 + 1] * 587 + rgba[i * 4 + 2] * 114) / 1000;
  }
  return { width: w, height: h, pixels };
}

/** A picture file or pasted image, scaled to fit. */
export async function pictureToFrame(picture: Blob): Promise<Frame | null> {
  const bitmap = await createImageBitmap(picture);
  try {
    return toGrey(bitmap, bitmap.width, bitmap.height, MAX_SIDE);
  } finally {
    bitmap.close();
  }
}

/** The camera's current frame, or null before the first one arrives. */
export function videoToFrame(video: HTMLVideoElement): Frame | null {
  if (video.videoWidth === 0 || video.videoHeight === 0) return null;
  return toGrey(video, video.videoWidth, video.videoHeight, CAMERA_SIDE);
}

/**
 * Whether to offer the camera. Linux's web view has camera support off
 * and needs work in Tauri's web-view layer first (ADR 0028), so Linux
 * gets the picture option only.
 */
export function cameraOffered(): boolean {
  const linux = /Linux/i.test(navigator.userAgent) && !/Android/i.test(navigator.userAgent);
  return !linux && typeof navigator.mediaDevices?.getUserMedia === "function";
}
