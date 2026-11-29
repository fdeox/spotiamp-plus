import { emit } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

/**
 * @typedef {import('./spotify.svelte').SpotifyTrack} SpotifyTrack
 */

/**
 * A docked window being dragged (window-docking.svelte.js sends these as
 * `<label>Window`).
 * @typedef {{ DragStarted: null, DragEnded: null }} DockDrag
 */

/**
 * The events the windows send each other: name -> the payload's shape. The
 * enum-like ones carry one `{ Variant: value }` at a time.
 * @typedef {{
 *   playlistWindow: { event: DockDrag & { Ready: null, CloseRequested: null, PlayRequested: null, PauseRequested: null, StopRequested: null, TrackLoaded: SpotifyTrack, PlayNow: boolean, EndReached: null, LocalFilesPicked: string[], LocalTrackLoaded: { path: string, name: string, station?: string, durationMs: number, sampleRate?: number, kbps?: number }, StopAfterCurrentChanged: boolean, TitleRow: { position: number, name: string, durationMs: number, loaded: boolean } | null } },
 *   playerWindow: { event: DockDrag & { CloseRequested: null, UrlsDropped: string[], NextPressed: null, PreviousPressed: null, AddLocalFiles: string[], LocalFilesSent: { items: { path: string, name?: string, artist?: string, durationMs?: number, sampleRate?: number, kbps?: number }[], replace: boolean, play?: boolean }, JumpRequested: null, JumpToTimeRequested: null, OpenUrlRequested: null, StreamInfo: { path: string, station: string, title: string }, QueueRequested: null, PlayerReady: null, MenuRequested: null, UrlsAppended: string[], ShuffleChanged: boolean, RepeatChanged: number, TrackEnded: null, StopAfterCurrentToggle: null } },
 *   eqWindow: { event: DockDrag & { CloseRequested: null } },
 *   libraryWindow: { event: DockDrag },
 *   lyricsWindow: { event: DockDrag },
 *   statsWindow: { event: DockDrag },
 *   visualizerWindow: { event: DockDrag },
 *   artWindow: { event: DockDrag },
 *   player: { event: { Paused: { uri: string, position_ms: number }, Playing: { uri: string, position_ms: number }, Stopped: { uri: string }, EndOfTrack: { uri: string }, Unavailable: { uri: string }, PositionCorrection: { uri: string, position_ms: number }, PositionChanged: { uri: string, position_ms: number }, Seeked: { uri: string, position_ms: number } } },
 *   trackPosition: { event: { index: number, length: number } },
 *   lyrics: { event: { uri: string | null, positionMs: number, playing: boolean,
 *     song: { key: string, artist: string, title: string, durationMs: number, live: boolean, timed?: boolean } | null } },
 *   uiScale: { event: { scale: number } },
 *   art: { event: { uri: string | null, appSong: { artist: string, title: string } | null, playing: boolean, title: string, path?: string | null } },
 *   lyricsSeek: { event: { uri: string, positionMs: number } },
 *   seekTo: { event: { positionMs: number } },
 *   skinChanged: { event: { skin: string, from?: string, name?: string } },
 *   forwardedKey: { event: { key: string, shift: boolean, ctrl: boolean, alt?: boolean } },
 *   skinState: { event: { title: string, artist?: string, album?: string, positionMs: number, durationMs: number, state: "playing" | "paused" | "stopped",
 *     volume: number, balance: number, kbps: number, khz: number, shuffle: boolean, repeat: number, art: string | null } },
 *   skinCommand: { event: { volume?: number, balance?: number, shuffle?: boolean, repeat?: number,
 *     play?: boolean, pause?: boolean, stop?: boolean, next?: boolean, previous?: boolean } },
 *   skinPlaylist: { event: { rows: { title: string, durationMs: number, queued: number }[], current: number } },
 *   skinPlaylistCommand: { event: { play?: number, queue?: number, remove?: number, move?: [number, number], ask?: boolean,
 *     openUrl?: string, saveList?: string, loadNames?: boolean, select?: number[], update?: boolean } },
 *   modernMenu: { event: { name: string } },
 *   modernDialog: { event: { kind: "jump" | "time" | "url" | "savelist" | "toast" | "card", text?: string } },
 *   modernUpdate: { event: { version: string } },
 *   modernFace: { event: boolean },
 *   modernLook: { event: null },
 * }} WindowEventTypes
 */

/**
 * The windows that dock, by their drag event's name.
 * @typedef {"playerWindow" | "playlistWindow" | "eqWindow" | "libraryWindow" | "lyricsWindow" | "statsWindow" | "visualizerWindow" | "artWindow"} DockEventName
 */

/**
 * @template {keyof WindowEventTypes} T
 * @template {keyof WindowEventTypes[T]["event"]} T2
 * @param {T} key
 * @param {{[P in T2]: WindowEventTypes[T]["event"][P]}} event
 */
export async function emitWindowEvent(key, event) {
    await emit(key, event);
}

const CURRENT_WINDOW = getCurrentWindow();

/**
 * @template {keyof WindowEventTypes} T
 * @param {T} key
 * @param {(event: WindowEventTypes[T]["event"]) => void} callback
 */
export async function subscribeToWindowEvent(key, callback) {
    return await CURRENT_WINDOW.listen(key, (event) => { callback(event.payload) });
}
