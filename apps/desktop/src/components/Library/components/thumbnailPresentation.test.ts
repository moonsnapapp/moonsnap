import { describe, expect, it } from 'vitest';

import type { CaptureListItem } from '../../../types';
import { getCaptureThumbnailFit } from './thumbnailPresentation';

function createCapture(overrides: Partial<CaptureListItem> = {}): CaptureListItem {
  return {
    id: 'capture-1',
    created_at: '2026-03-07T00:00:00.000Z',
    updated_at: '2026-03-07T00:00:00.000Z',
    capture_type: 'region',
    dimensions: { width: 1920, height: 1080 },
    thumbnail_path: 'thumb.png',
    image_path: 'image.png',
    has_annotations: false,
    tags: [],
    favorite: false,
    is_missing: false,
    ...overrides,
  };
}

describe('getCaptureThumbnailFit', () => {
  it('preserves a short still-image thumbnail instead of upscaling it', () => {
    const capture = createCapture({
      dimensions: { width: 803, height: 101 },
    });

    expect(getCaptureThumbnailFit(capture)).toBe('preserve');
  });

  it('fits a normal screenshot without cropping it into the square card', () => {
    const capture = createCapture({
      dimensions: { width: 1093, height: 762 },
    });

    expect(getCaptureThumbnailFit(capture)).toBe('preserve');
  });

  it('preserves still images when stored dimensions are unavailable', () => {
    const capture = createCapture({
      dimensions: { width: 0, height: 0 },
    });

    expect(getCaptureThumbnailFit(capture)).toBe('preserve');
  });

  it('keeps videos on cover mode', () => {
    const capture = createCapture({
      capture_type: 'video',
      dimensions: { width: 320, height: 120 },
    });

    expect(getCaptureThumbnailFit(capture)).toBe('cover');
  });
});
