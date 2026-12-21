import type { OcrAnchor, OcrRoi } from '../../API';
import type { SubtitleStyle } from '$lib/core/Subtitles.svelte';
import {
  clampOcrRoi,
  OCR_EXTRA_STYLE_NAME,
  type OcrRegionStyleAssignment,
} from '$lib/core/OcrUtils';
import type { OcrRegionState, RegionStyleError } from './types';

let nextRegionId = 1;

export function nextRegionStyleName(
  existing: readonly OcrRegionState[],
  styles: readonly SubtitleStyle[],
): string {
  const names = new Set(styles.map((style) => style.name));
  for (const region of existing) {
    if (region.styleMode === 'new' && region.styleName.trim()) names.add(region.styleName.trim());
  }
  let index = 1;
  while (names.has(`REGION_${index}`)) index += 1;
  return `REGION_${index}`;
}

export function createRegion(
  rect: OcrRoi,
  hitCount: number,
  existing: readonly OcrRegionState[],
  styles: readonly SubtitleStyle[],
): OcrRegionState {
  const clamped = clampOcrRoi(rect);
  return {
    id: nextRegionId++,
    x: clamped.x,
    y: clamped.y,
    width: clamped.width,
    height: clamped.height,
    hitCount,
    styleMode: 'new',
    style: styles[0],
    styleName: nextRegionStyleName(existing, styles),
  };
}

export function replaceRegionsFromAnchors(
  previous: readonly OcrRegionState[],
  anchors: readonly OcrAnchor[],
  styles: readonly SubtitleStyle[],
): OcrRegionState[] {
  if (anchors.length === 0) return [...previous];
  const next: OcrRegionState[] = [];
  for (const [index, anchor] of anchors.entries()) {
    const prev = previous[index];
    const region = createRegion(
      { x: anchor.x, y: anchor.y, width: anchor.width, height: anchor.height },
      anchor.hitCount,
      [...previous, ...next],
      styles,
    );
    if (prev) {
      region.styleMode = prev.styleMode;
      region.style = prev.style;
      region.styleName = prev.styleName;
    }
    next.push(region);
  }
  return next;
}

export function regionStyleError(
  region: OcrRegionState,
  styleNames: readonly string[],
): RegionStyleError {
  if (region.styleMode !== 'new') return null;
  const name = region.styleName.trim();
  if (!name) return 'empty';
  if (name === OCR_EXTRA_STYLE_NAME) return 'reserved';
  if (styleNames.includes(name)) return 'duplicate';
  return null;
}

export function regionAnchors(regions: readonly OcrRegionState[]): OcrAnchor[] {
  return regions.map((region) => ({
    x: region.x,
    y: region.y,
    width: region.width,
    height: region.height,
    hitCount: region.hitCount,
  }));
}

export function regionStyleAssignments(
  regions: readonly OcrRegionState[],
): OcrRegionStyleAssignment[] {
  return regions.map((region) => region.styleMode === 'use'
    ? { type: 'use', style: region.style }
    : { type: 'new', name: region.styleName.trim() });
}

export function regionStyleLabel(region: OcrRegionState): string {
  if (region.styleMode === 'use') return region.style?.name ?? '';
  return region.styleName.trim() || '…';
}

export function regionPixelSummary(region: OcrRegionState, resolution: readonly [number, number]): string {
  const [dw, dh] = resolution;
  const px = Math.round(region.x * dw);
  const py = Math.round(region.y * dh);
  const pw = Math.round(region.width * dw);
  const ph = Math.round(region.height * dh);
  return `${px}, ${py} — ${pw} × ${ph} px`;
}

export function setRegionPercent(
  region: OcrRegionState,
  field: 'x' | 'y' | 'width' | 'height',
  percent: number,
) {
  if (!Number.isFinite(percent)) return;
  const rect = {
    x: region.x,
    y: region.y,
    width: region.width,
    height: region.height,
  };
  rect[field] = percent / 100;
  updateRegionRect(region, rect);
}

export function updateRegionRect(
  region: OcrRegionState,
  rect: { x: number; y: number; width: number; height: number },
) {
  const clamped = clampOcrRoi(rect);
  region.x = clamped.x;
  region.y = clamped.y;
  region.width = clamped.width;
  region.height = clamped.height;
}
