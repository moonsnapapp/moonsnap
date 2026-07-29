import type { CaptureListItem } from '../../../types';

export type ThumbnailFitMode = 'cover' | 'preserve';

const NON_IMAGE_CAPTURE_TYPES = new Set(['video', 'gif']);

/**
 * Keep still-image thumbnails within their frame without cropping or upscaling
 * a short edge. Media thumbnails remain full-bleed.
 */
export function getCaptureThumbnailFit(capture: CaptureListItem): ThumbnailFitMode {
  return NON_IMAGE_CAPTURE_TYPES.has(capture.capture_type) ? 'cover' : 'preserve';
}
