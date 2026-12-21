import type { OcrLanguageInfo } from '../../API';
import type { SubtitleStyle } from '$lib/core/Subtitles.svelte';

export type OcrDialogMode = 'hardSub' | 'vobSub';
export type DragHandle = 'move' | 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';
export type RegionStyleMode = 'use' | 'new';

export type OcrRegionState = {
  id: number;
  x: number;
  y: number;
  width: number;
  height: number;
  hitCount: number;
  styleMode: RegionStyleMode;
  style: SubtitleStyle;
  styleName: string;
};

export type RegionStyleError = 'empty' | 'reserved' | 'duplicate' | null;

export const FALLBACK_LANGUAGES: OcrLanguageInfo[] = [
  { tag: 'auto', displayName: 'Auto / Multilingual (50+ Languages)', installed: true },
  { tag: 'multi', displayName: 'Multilingual Mixed (CJK + Latin)', installed: true },
  { tag: 'zh-Hans', displayName: '简体中文 (Simplified Chinese)', installed: true },
  { tag: 'zh-Hant', displayName: '繁體中文 (Traditional Chinese)', installed: true },
  { tag: 'ja', displayName: '日本語 (Japanese)', installed: true },
  { tag: 'en', displayName: 'English', installed: true },
  { tag: 'fr', displayName: 'Français (French)', installed: true },
  { tag: 'de', displayName: 'Deutsch (German)', installed: true },
  { tag: 'it', displayName: 'Italiano (Italian)', installed: true },
  { tag: 'es', displayName: 'Español (Spanish)', installed: true },
];
