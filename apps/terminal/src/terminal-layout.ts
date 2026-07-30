/**
 * Native parks background Terminal WebViews at 256x256. This keeps WebKit's
 * accessibility descendants out of the degenerate 32x32 geometry that AppKit
 * rejects while avoiding overlapping full-size WKWebViews. The live xterm grid
 * must keep its previous dimensions while parked; fitting resumes only after
 * the real Terminal viewport is restored.
 */
export function terminalLayoutCanFit(width: number, height: number): boolean {
  return Number.isFinite(width) && Number.isFinite(height) &&
    width > 256 && height > 256;
}
