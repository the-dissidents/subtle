<script lang="ts">
console.info('App loading', performance.now());

import { derived, get } from 'svelte/store';
import { _, locale, isLoading } from 'svelte-i18n';
import * as i18n from 'svelte-i18n';

i18n.register('en', () => import('./locales/en.json'));
i18n.register('zh-cn', () => import('./locales/zh-cn.json'));
i18n.register('zh-tw', () => import('./locales/zh-tw.json'));

import { DebugConfig, InterfaceConfig, MainConfig } from "$lib/config/Groups";
import { TableConfig } from "$lib/component/subtitleTable/Config";
import { MediaConfig } from "$lib/component/preview/Config";
import { TimelineConfig } from '$lib/component/timeline/Config';
import { Memorized } from '$lib/config/MemorizedValue.svelte';

MainConfig.addGroup('timeline', TimelineConfig);
MainConfig.addGroup('media', MediaConfig);
MainConfig.addGroup('table', TableConfig);

import { initWindowMenu } from '$lib/WindowMenu';
import EntryEdit from '$lib/EntryEdit.svelte';
import SubtitleTable from '$lib/component/subtitleTable/SubtitleTable.svelte';
import Timeline from '$lib/component/timeline/Timeline.svelte';
import Preview from '$lib/component/preview/Preview.svelte';

import { Resizer, TabPage, TabView, Tooltip, Banner } from '@the_dissidents/svelte-ui';
import { BugIcon, CircleXIcon, ClosedCaptionIcon, CommandIcon, DownloadIcon, FileHeadphoneIcon, FilePlusCornerIcon, FilmIcon, FolderOpenIcon, Redo2Icon, SaveIcon, SavePlusIcon, SettingsIcon, SnailIcon, TriangleAlertIcon, Undo2Icon, UploadIcon } from '@lucide/svelte';

import PropertiesToolbox from '$lib/toolbox/PropertiesToolbox.svelte';
import SearchToolbox from '$lib/toolbox/SearchToolbox.svelte';
import TestToolbox from '$lib/toolbox/TestToolbox.svelte';
import UntimedToolbox from '$lib/toolbox/UntimedToolbox.svelte';
import ReferencesToolbox from '$lib/toolbox/ReferencesToolbox.svelte';
import ReviewToolbox from '$lib/toolbox/ReviewToolbox.svelte';

import { DialogCommands } from '$lib/frontend/Dialogs';
import { Interface, InterfaceCommands, MEDIA_EXTENSIONS } from '$lib/frontend/Interface';
import { Playback, PlaybackCommands } from '$lib/frontend/Playback';
import { Source, SourceCommands } from '$lib/frontend/Source';
import { KeybindingManager } from '$lib/frontend/Keybinding';
import { Editing, Selection } from '$lib/frontend/Editing';
import { Compatibility } from '$lib/frontend/Compatibility.svelte';
import { Frontend } from '$lib/frontend/Frontend';

import { Basic } from '$lib/Basic';
import { Debug, GetLevelFilter } from '$lib/Debug';
import { MAPI } from '$lib/API';
import { Fonts } from '$lib/Fonts';
import { Dialog } from '$lib/dialog';
import DialogOutlet, { openDialog } from '$lib/DialogOutlet.svelte';
import { COMPATIBILITY_ENCODINGS, CompatibilityEncodingId } from '$lib/core/Compatibility';

import * as z from "zod/v4-mini";
import { onMount } from 'svelte';
import { getVersion } from '@tauri-apps/api/app';
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { listen } from '@tauri-apps/api/event';
import { Menu } from '@tauri-apps/api/menu';
import { arch, platform, version } from '@tauri-apps/plugin-os';
import { restoreStateCurrent, saveWindowState, StateFlags } from '@tauri-apps/plugin-window-state';

const appWindow = getCurrentWebviewWindow();

let leftPane: HTMLElement | undefined = $state();
let editTable: HTMLElement | undefined = $state();
let videoCanvasContainer: HTMLElement | undefined = $state();
let timelineCanvasContainer: HTMLDivElement | undefined = $state();

let statusTwinkling = $state(false);

let status = Frontend.status;
let toolboxFocus = Frontend.toolboxFocus;
let loadState = Playback.loadState;
let filenameDisplay =
  derived([Source.currentFile, Source.fileChanged, _],
    ([x, y]) => `${x ? Basic.getFilename(x) : $_('untitled')}${y ? '*' : ''}`);

const me = {};

let undoRedoUpdateCounter = $state(0);
Source.onUndoBufferChanged.bind(me, () => {
  undoRedoUpdateCounter++;
});

let selectionLength = $state(0);
Editing.onSelectionChanged.bind(me, () => {
  selectionLength = Selection.size;
});

status.subscribe(() => {
  // twinkle status bar
  if (InterfaceConfig.data.statusBarTwinkle)
    statusTwinkling = true;
});

MainConfig.hook(() => InterfaceConfig.data.fontSize,
  (v) => document.documentElement.style.setProperty('--fontSize', `${v}px`));

MainConfig.hook(() => InterfaceConfig.data.fontFamily,
  (v) => document.documentElement.style.setProperty('--fontFamily', v));

MainConfig.hook(() => InterfaceConfig.data.editorFontSize,
  (v) => document.documentElement.style.setProperty('--editorFontSize', `${v}px`));

MainConfig.hook(() => InterfaceConfig.data.editorFontFamily,
  (v) => document.documentElement.style.setProperty('--editorFontFamily', v));

MainConfig.hook(() => InterfaceConfig.data.monospaceFontFamily,
  (v) => document.documentElement.style.setProperty('--monospaceFontFamily', v));

// eslint-disable-next-line @typescript-eslint/no-misused-promises
MainConfig.hook(() => InterfaceConfig.data.language, async (lang) => {
  await locale.set(lang);
  await initWindowMenu();
  await Debug.debug('language =', lang);
});

MainConfig.hook(() => InterfaceConfig.data.autosaveInterval, (v) => {
  Source.startAutoSave();
  void Debug.debug('autosave interval =', v);
});

MainConfig.hook(() => DebugConfig.data.redirectLogs, (v) => {
  Debug.redirectNative = v;
  void Debug.debug('redirectLogs =', v);
});

MainConfig.hook(() => DebugConfig.data.logLevel, (v) => {
  Debug.filterLevel = GetLevelFilter[v as keyof typeof GetLevelFilter];
  void Debug.debug('webview filter level =', v);
});

MainConfig.hook(() => DebugConfig.data.persistentLogLevel, (v) =>
  void Debug.setPersistentFilterLevel(GetLevelFilter[v as keyof typeof GetLevelFilter]));

let settingTheme = false;
// eslint-disable-next-line @typescript-eslint/no-misused-promises
MainConfig.hook(() => InterfaceConfig.data.theme, async (theme) => {
  if (settingTheme) return;
  settingTheme = true;
  await appWindow.setTheme(theme == 'light' ? 'light'
                          : theme == 'dark' ? 'dark'
                          : undefined);
  settingTheme = false;
  await Debug.debug('changed theme', InterfaceConfig.data.theme);
});

void appWindow.onCloseRequested(async (ev) => {
  if (!await Interface.warnIfNotSaved()) {
    ev.preventDefault();
    return;
  }

  $videoH = videoCanvasContainer!.clientHeight;
  $timelineH = timelineCanvasContainer!.clientHeight;
  $editorH = editTable!.clientHeight;
  $leftPaneW = leftPane!.clientWidth;
  await Memorized.save();
  await Interface.savePublicConfig();
  await saveWindowState(StateFlags.ALL);
});

// eslint-disable-next-line @typescript-eslint/no-misused-promises
void appWindow.onDragDropEvent(async (ev) => {
  if (ev.payload.type == 'drop') {
    const path = ev.payload.paths.at(0);
    if (!path) return Debug.early();

    if (MEDIA_EXTENSIONS.includes(path.split('.').at(-1)!.toLowerCase())) {
      await Interface.openVideo(path);
    } else {
      if (!await Interface.warnIfNotSaved()) return;
      await Interface.openFile(path);
    }
  }
});

let editorH = Memorized.$('editorH', z.number(), 125);
let timelineH = Memorized.$('timelineH', z.number(), 150);
let leftPaneW = Memorized.$('leftPaneW', z.number(), 300);
let videoH = Memorized.$('videoH', z.number(), 200);

// eslint-disable-next-line @typescript-eslint/no-misused-promises
Memorized.onInitialize(async () => {
  await restoreStateCurrent(StateFlags.ALL);
  videoCanvasContainer!.style.height = `${$videoH}px`;
  timelineCanvasContainer!.style.height = `${$timelineH}px`;
  editTable!.style.height = `${$editorH}px`;
  leftPane!.style.width = `${$leftPaneW}px`;
});

async function openFileFromOS(file: string) {
  if (!await Interface.warnIfNotSaved()) return;
  await Interface.openFile(file);
  Source.startAutoSave();
}

async function init() {
  await Promise.all([
    i18n.init({ fallbackLocale: 'zh-cn', initialLocale: 'en' }),
    Debug.init(),
    MainConfig.init(),
    KeybindingManager.init(),
    Fonts.init(),
    Memorized.init(),
    getVersion().then((x) =>
      appWindow.setTitle(`subtle beta ${x} (${platform()}-${version()}/${arch()})`)),
  ]);
  await Debug.info('ending init', performance.now());

  void listen<string>('opened-file', (e) => {
    void openFileFromOS(e.payload);
  });
}
void init();

let errorBanner = $state({open: false});
Debug.onError.bind({}, (origin, _msg) => {
  if (origin == 'ffmpeg') return;
  errorBanner.open = true;
});

let versionBanner = $state({open: false});
onMount(() => {
  const popoverSupported = Object.prototype.hasOwnProperty.call(HTMLElement.prototype, 'popover');
  if (!popoverSupported) {
    versionBanner.open = true;
  }
  $inspect(Source.subs.compatibilityMode);
});

const observer = new PerformanceObserver((list) => {
  for (const entry of list.getEntries())
    if (entry.name === 'first-contentful-paint')
      void Debug.info(`------ FCP at ${entry.startTime}ms`);
});
observer.observe({ type: 'paint', buffered: true });
</script>

<svelte:window
  onload={async () => {
    const time = performance.now();
    const version = await MAPI.getWebviewVersion();
    void getVersion().then((x) => Debug.info(`------ SUBTLE ${x} on ${Basic.architecture} ${Basic.platform} ${Basic.osVersion} webview=${version} | load time: ${time}`));

    Editing.init();
    await Source.init();

    for (const file of await MAPI.takePendingFiles())
      await openFileFromOS(file);
  }}
  onbeforeunload={(ev) => {
    if (get(Source.fileChanged)) ev.preventDefault();
  }}
/>

{#if $isLoading}
<!-- loading locales -->
{:else}

<!-- dialogs -->
<DialogOutlet />

<Banner style='error' bind:open={errorBanner.open}
  text={$_('msg.errorbanner')}
  buttons={[
    { name: 'open', localizedName: () => $_('msg.errorbanner-open') },
    { name: 'more', localizedName: () => $_('msg.errorbanner-more') },
    { name: 'close', localizedName: () => $_('dismiss') }
  ]}
  onSubmit={async (x) => {
    if (x == 'open') await MAPI.openDevtools();
    if (x == 'more') openDialog(Dialog.bugs);
  }}/>

<Banner style='error' bind:open={versionBanner.open}
  text={$_('msg.versionbanner')}/>

<main class="vlayout container fixminheight">
  <!-- toolbar -->
  <header>
    <ul class='menu'>
      <li>
        <Tooltip text={$_('menu.new-file')} position="bottom">
          <button onclick={() => InterfaceCommands.newFile.menu()}>
            <FilePlusCornerIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.open')} position="bottom">
          <button onclick={() => InterfaceCommands.openMenu.menu()}>
            <FolderOpenIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.save')} position="bottom">
          <button onclick={() => InterfaceCommands.save.menu()}>
            <SaveIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.save-as')} position="bottom">
          <button onclick={() => InterfaceCommands.saveAs.menu()}>
            <SavePlusIcon />
          </button>
        </Tooltip>
      </li>
      <li class='separator'></li>
      <li>
        <Tooltip text={$_('menu.import')} position="bottom">
          <button onclick={() => InterfaceCommands.import.menu()}>
            <DownloadIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.export')} position="bottom">
          <button onclick={() => InterfaceCommands.exportMenu.menu()}>
            <UploadIcon />
          </button>
        </Tooltip>
      </li>
      <li class='separator'></li>
      {#key undoRedoUpdateCounter}
      <li>
        <Tooltip text={$_('menu.undo')} position="bottom">
          <button onclick={() => SourceCommands.undo.call()}
              disabled={!Source.canUndo()}>
            <Undo2Icon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.redo')} position="bottom">
          <button onclick={() => SourceCommands.redo.call()}
              disabled={!Source.canRedo()}>
            <Redo2Icon />
          </button>
        </Tooltip>
      </li>
      {/key}
      <li class='separator'></li>
      <li><button onclick={() => InterfaceCommands.openVideo.call()}>
        <FilmIcon />&nbsp;{$_('menu.open-video')}
      </button></li>
      <li>
        <Tooltip text={$_('menu.select-audio-stream')} position="bottom">
          <button onclick={() => PlaybackCommands.selectAudioStream.call()}
              disabled={$loadState !== 'loaded'}>
            <FileHeadphoneIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('action.extract-subtitle-track')} position="bottom">
          <button onclick={() => PlaybackCommands.extractSubtitles.call()}
              disabled={$loadState !== 'loaded'}>
            <ClosedCaptionIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.close-video')} position="bottom">
          <button onclick={() => InterfaceCommands.closeVideo.call()}
              disabled={$loadState !== 'loaded'}>
            <CircleXIcon />
          </button>
        </Tooltip>
      </li>
      <li class='separator'></li>
      <li class="label">{$filenameDisplay}</li>

      <li class='compat'>
        <Tooltip text={$_('menu.compatibility-mode')} position="bottom">
          <button aria-label={$_('menu.compatibility-mode')}
                  class:active={!!Source.subs.compatibilityMode}
                  onclick={async () => {
                    await (await Menu.new({ items: [
                      ...Object.entries(COMPATIBILITY_ENCODINGS).map(([k, v]) => ({
                        text: v,
                        checked: Source.subs.compatibilityMode == k,
                        action: () => {
                          Source.subs.compatibilityMode = k as CompatibilityEncodingId;
                          // Compatibility.update(k as CompatibilityEncodingId);
                        }
                      })),
                      { item: 'Separator' },
                      ...Source.subs.compatibilityMode ? [{
                        text: '关闭',
                        action: () => Compatibility.update(null)
                      }] : []
                    ] })).popup();
                  }}>
            <SnailIcon />
            {#if Source.subs.compatibilityMode}
              <span>兼容模式：
                {COMPATIBILITY_ENCODINGS[Source.subs.compatibilityMode]}
              </span>
            {/if}
          </button>
        </Tooltip>
      </li>

      <li class='separator'></li>
      <li>
        <Tooltip text={$_('menu.bug')} position="bottom">
          <button aria-label={$_('menu.bug')}
                  onclick={() => DialogCommands.reportBugs.call()}>
            <BugIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.keybinding')} position="bottom">
          <button aria-label={$_('menu.keybinding')}
                  onclick={() => DialogCommands.openKeybinding.call()}>
            <CommandIcon />
          </button>
        </Tooltip>
      </li>
      <li>
        <Tooltip text={$_('menu.configuration')} position="bottom">
          <button aria-label={$_('menu.configuration')}
                  onclick={() => DialogCommands.openConfiguration.call()}>
            <SettingsIcon />
          </button>
        </Tooltip>
      </li>
    </ul>
  </header>

  <!-- body -->
  <div class='hlayout flexgrow fixminheight'>
    <div bind:this={leftPane} style="width: 300px;" class="fixminheight vlayout isolated">
      <!-- video -->
      <div bind:this={videoCanvasContainer}>
        <Preview />
      </div>
      <!-- resizer -->
      <div>
        <Resizer first={videoCanvasContainer} minValue={100} />
      </div>
      <!-- toolbox -->
      <div class="flexgrow fixminheight">
        <TabView bind:current={$toolboxFocus}>
          <TabPage id='properties'>
            {#snippet header()}{$_('tab.properties')}{/snippet}
            <PropertiesToolbox/>
          </TabPage>
          <TabPage id='untimed'>
            {#snippet header()}{$_('tab.untimed-text')}{/snippet}
            <UntimedToolbox/>
          </TabPage>
          <TabPage id='search'>
            {#snippet header()}{$_('tab.search-replace')}{/snippet}
            <SearchToolbox/>
          </TabPage>
          <TabPage id='references'>
            {#snippet header()}
              <Tooltip position='top' text={$_('msg.experimental')}>
                {$_('tab.references')}<span><TriangleAlertIcon/></span>
              </Tooltip>
            {/snippet}
            <ReferencesToolbox/>
          </TabPage>
          <TabPage id='review'>
            {#snippet header()}{$_('tab.review')}{/snippet}
            <ReviewToolbox/>
          </TabPage>
          {#if DebugConfig.data.showTestToolbox}
            <TabPage id='test'>
              {#snippet header()}Test{/snippet}
              <TestToolbox/>
            </TabPage>
          {/if}
        </TabView>
      </div>
    </div>
    <div style="width: 10px;">
      <Resizer vertical={true} minValue={200} first={leftPane} />
    </div>
    <div class="flexgrow fixminheight vlayout isolated">
      <!-- edit box -->
      <div bind:this={editTable} style="height: 125px; padding-top: 3px">
        <EntryEdit />
      </div>
      <!-- resizer -->
      <div><Resizer first={editTable} minValue={125} /></div>
      <!-- table view -->
      <div class='flexgrow isolated' style="padding-bottom: 6px">
        <SubtitleTable />
      </div>
    </div>
  </div>
  <!-- resizer -->
  <div>
    <Resizer first={timelineCanvasContainer!} reverse={true} />
  </div>
  <!-- timeline -->
  <div bind:this={timelineCanvasContainer}>
    <Timeline />
  </div>

  <!-- status bar -->
  <footer
    class={[{twinkling: statusTwinkling}, $status.type]}
    onanimationend={() => statusTwinkling = false}
  >
    <div class="message">
      {$status.msg}
    </div>
    {#if selectionLength > 0}
      <div class="border">
        <span class="label">{$_('msg.selected-entries-count')}</span>
        {selectionLength}
      </div>
    {/if}
  </footer>
</main>

{/if}

<style lang='scss'>
@media (prefers-color-scheme: light) {
  footer {
    background-color: var(--uchu-yin-2);
  }
  ul.menu {
    background-color: var(--uchu-yin-4);

    button {
      background-color: transparent;
      color: white;
      &[disabled] {
        color: gainsboro;
      }
      &:not([disabled]):hover {
        background-color: var(--uchu-yin-3) !important;
      }
    }
    .label {
      color: rgb(226, 223, 223);
      background-color: transparent;
    }
    .separator {
      background-color: rgb(193, 193, 193);
    }
  }
  .twinkling.error {
    --twinkle-color: var(--uchu-red-3);
  }
  .twinkling.info {
    --twinkle-color: var(--uchu-blue-3);
  }
}

@media (prefers-color-scheme: dark) {
  footer, ul.menu {
    background-color: var(--uchu-yin-7);
  }
  ul.menu button {
    color: white;
    background-color: transparent;
    &:not([disabled]):hover {
      background-color: var(--uchu-yin-6) !important;
    }
    &[disabled] {
      color: var(--uchu-yin-4);
    }
  }
  ul.menu .label {
    color: rgb(226, 223, 223);
    background-color: transparent;
  }
  ul.menu .separator {
    background-color: rgb(193, 193, 193);
  }
  .twinkling.error {
    --twinkle-color: var(--uchu-red-3);
  }
  .twinkling.info {
    --twinkle-color: var(--uchu-blue-3);
  }
}

@keyframes twinkle-effect {
  0% {
    box-shadow: 0 0 0px 0px rgba(0, 0, 0, 0.0);
  }
  50% {
    box-shadow: 0 0 2px 2px var(--twinkle-color);
  }
  100% {
    box-shadow: 0 0 0px 0px rgba(0, 0, 0, 0.0);
  }
}

.twinkling {
  animation: twinkle-effect 0.3s ease-in-out 1;
}

.container {
  margin: 0;
  padding: 10px;
  display: flex;
  flex-direction: column;
  justify-content: center;
  height: 100vh;
  max-height: 100vh;
  box-sizing: border-box;
}

.fixminheight {
  min-height: 0;
  min-width: 0;
}

ul.menu {
  border-radius: 4px;
  flex: none;
  list-style-type: none;
  margin: 0;
  padding: 0;
  overflow: hidden;
  display: flex;
  align-items: center;
  cursor: default;
  user-select: none; -webkit-user-select: none;
  -moz-user-select: none; -ms-user-select: none;

  li {
    display: flex;
    flex-direction: row;

    .active {
      background-color: gray;
    }

    &.compat span {
      margin-left: 5px;
      font-size: 90%;
    }
  }
}

header {
  margin: 0 0 5px 0;
}

footer {
  display: flex;
  flex-direction: row;
  border-radius: 4px;

  text-align: left;
  padding: 5px 0;
  margin: 5px 0 0 0;

  div {
    padding: 0 7px;
    font-size: 95%;
    line-height: normal;
    white-space: nowrap;

    &.border {
      border-left: 1px solid gray;
    }

    &.message {
      flex-grow: 1;
      font-size: 100%;
      overflow-x: scroll;
    }
  }

  span.label {
    opacity: 0.7;
  }
}

ul.menu li {
  float: left;
  flex: none;
}

ul.menu button {
  font-size: 1rem;
  display: flex;
  min-width: max-content;
  border: none;
  margin: 0;
  border-radius: 0;
  text-align: center;
  padding: 10px 15px 10px;
  text-decoration: none;
  box-shadow: none;
}

ul.menu .label {
  display: block;
  border: none;
  text-align: start;
  flex-grow: 1;
  height: 100%;
  text-decoration: none;
  padding: 0 10px 0 10px;
}

ul.menu .separator {
  width: 1px;
  min-height: 30px;
  display: block;
  margin: 0 10px;
}
</style>
