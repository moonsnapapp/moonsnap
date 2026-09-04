import { useMemo, type CSSProperties } from 'react';

import {
  getCameraOnlyTransitionOpacity,
  useInterpolatedScene,
} from '../../../hooks/useSceneMode';
import type { CropConfig, SceneMode } from '../../../types';
import { hasEnabledCrop } from '../../../utils/videoContentDimensions';
import type { SceneModeRendererProps } from './sceneTypes';

export function useVideoCropViewportStyle(
  cropConfig: CropConfig | undefined,
  videoWidth: number,
  videoHeight: number,
): CSSProperties {
  return useMemo(
    () => getVideoCropViewportStyle(cropConfig, videoWidth, videoHeight),
    [cropConfig, videoHeight, videoWidth],
  );
}

export function getVideoCropViewportStyle(
  cropConfig: CropConfig | undefined,
  videoWidth: number,
  videoHeight: number,
): CSSProperties {
  if (!cropConfig || !hasEnabledCrop(cropConfig)) return {};

  return {
    position: 'absolute',
    width: `${(videoWidth / cropConfig.width) * 100}%`,
    height: `${(videoHeight / cropConfig.height) * 100}%`,
    left: `${(-cropConfig.x / cropConfig.width) * 100}%`,
    top: `${(-cropConfig.y / cropConfig.height) * 100}%`,
    minWidth: 0,
    minHeight: 0,
    maxWidth: 'none',
    maxHeight: 'none',
    objectFit: 'fill',
  };
}

export function getStaticFrameOpacity(defaultSceneMode: SceneMode): number {
  return defaultSceneMode === 'cameraOnly' ? 0 : 1;
}

export function getLayerVisibilityStyle(isVisible: boolean): CSSProperties {
  return {
    visibility: isVisible ? 'visible' : 'hidden',
    pointerEvents: isVisible ? 'auto' : 'none',
  };
}

export function getCombinedSceneFilter(
  sceneBlur: number,
  motionBlurFilter: string | undefined,
): string | undefined {
  const sceneBlurFilter = sceneBlur > 0.01 ? `blur(${sceneBlur * 20}px)` : undefined;
  return [sceneBlurFilter, motionBlurFilter].filter(Boolean).join(' ') || undefined;
}

export function getDynamicScreenStyle(
  screenOpacity: number,
  combinedFilter: string | undefined,
): CSSProperties {
  return { position: 'absolute', inset: 0, opacity: screenOpacity, filter: combinedFilter };
}

export function getFullscreenWebcamStyle(
  scene: ReturnType<typeof useInterpolatedScene>,
): CSSProperties {
  return {
    position: 'absolute',
    zIndex: 10,
    opacity: getCameraOnlyTransitionOpacity(scene),
    filter: scene.cameraOnlyBlur > 0.01 ? `blur(${scene.cameraOnlyBlur * 10}px)` : undefined,
    inset: 0,
    transform: `scale(${scene.cameraOnlyZoom})`,
  };
}

export function hasDynamicSceneModeFeatures(props: SceneModeRendererProps) {
  return Boolean(props.webcamVideoPath || props.cursorRecording || props.sceneSegments?.length);
}
