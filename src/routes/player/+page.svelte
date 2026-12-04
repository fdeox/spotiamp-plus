<script>
  import { invoke } from "@tauri-apps/api/core";

  import {
    handleError,
    handleDrop,
    REACTIVE_WINDOW_SIZE,
    SKIN_APPLIED,
  } from "$lib/common.svelte.js";
  import {
    emitWindowEvent,
    subscribeToWindowEvent,
  } from "$lib/events.svelte.js";
  import {
    durationToMMSS,
    durationToString,
    SpotifyTrack,
  } from "$lib/spotify.svelte.js";
  import TextTicker from "../../TextTicker.svelte";
  import WinampTitle from "../../WinampTitle.svelte";
  import { winampPeAvailable } from "$lib/modern/skin/winampPe";
  import MiniTime from "../../MiniTime.svelte";
  import MainVis from "../../MainVis.svelte";
  import NumberDisplay from "../../NumberDisplay.svelte";
  import { onMount, untrack } from "svelte";
  import { emit, listen } from "@tauri-apps/api/event";
  import { ask, message } from "@tauri-apps/plugin-dialog";
  import { relaunch } from "@tauri-apps/plugin-process";
  import { Visualizer } from "$lib/visualizer.svelte";
  import {
    currentMonitor,
    getCurrentWindow,
    Window,
  } from "@tauri-apps/api/window";
  import {
    boundingRect,
    isDocked,
    makeTauriWindowDraggable,
    rectFromPositionAndSize,
    SNAP_DISTANCE,
    snapPosition,
    snapRectIntoBounds,
    STICKY_SNAP_DISTANCE,
  } from "$lib/window-docking.svelte.js";
  import { watchWindowActive } from "$lib/window-active.js";
  import { getVersion } from "@tauri-apps/api/app";

  // lit while this window is in front, dim otherwise (lib/window-active.js)
  let windowActive = $state(true);
  onMount(() => watchWindowActive((active) => (windowActive = active)));

  /** @type {{data: import('./$types').PageData}} */
  const { data: playerSettings } = $props();

  // Controller ("free") mode: no librespot player exists — the page mirrors
  // and drives the official Spotify app through the smtc_* commands instead.
  // Every player-backend invoke below is guarded on this.
  // (the settings as the window opened: page data, not live)
  const controllerMode = untrack(() => playerSettings.controller_mode === true);

  function initialVolume() {
    return playerSettings.volume;
  }

  function initialShowPlaylist() {
    return playerSettings.show_playlist;
  }

  function initialShowEq() {
    return playerSettings.show_eq ?? false;
  }

  function initialWindowshadeActive() {
    return playerSettings.windowshade_active ?? false;
  }

  /**
   * The loaded track is normally a Spotify track; local files reuse the same
   * slot with an `isLocal`/`path` marker (the Spotify fields go unused and the
   * transport routes on `isLocal`), so the type carries those as optional.
   * @type {(SpotifyTrack & { isLocal?: boolean, isStream?: boolean, remembered?: boolean, stationName?: string, songTitle?: string, path?: string, sampleRate?: number, kbps?: number }) | undefined}
   */
  let loadedTrack = $state();
  let volume = $state(initialVolume());
  // -100 (full left) .. 0 (centre) .. +100 (full right)
  let balance = $state(0);
  let sliderSeekPosition = $state(0);
  let seekPosition = $state(0);
  // Wall-clock anchor for interpolating the playback position between backend
  // updates. Advancing seekPosition by elapsed real time (rather than a fixed
  // +1s per tick) keeps the clock from drifting when timers fire irregularly.
  let positionAnchorMs = 0;
  let positionAnchorAt = 0;

  /**
   * Set the playback position and re-anchor the interpolation clock to now.
   * @param {number} positionMs
   */
  function setPosition(positionMs) {
    seekPosition = positionMs;
    positionAnchorMs = positionMs;
    positionAnchorAt = performance.now();
  }
  let showPlaylist = $state(initialShowPlaylist());
  let showEq = $state(initialShowEq());
  // 🦙 hidden about screen (click the titlebar logo)
  let showLlama = $state(false);
  let appVersion = $state("");
  // Version comes from the Rust side (Tauri config), so the About box can't
  // drift from the version that actually shipped.
  async function openAbout() {
    if (!appVersion) appVersion = await invoke("app_version").catch(() => "");
    showLlama = true;
  }
  /** @param {"github" | "discord" | "license"} target — must match the Rust allowlist */
  const openLink = (target) => invoke("open_external", { target }).catch(() => {});
  // the currently-playing track uri (from backend events), broadcast to the
  // lyrics window along with the interpolated position
  let currentTrackUri = $state(/** @type {string | null} */ (null));
  // track's place in the playlist, for Discord's "(N of M)" party
  let playlistPos = $state({ index: 0, length: 0 });
  /** the Spotify song last seen playing, and where (for carrying on after a dropped connection) */
  let lastPlaying = { at: 0, uri: /** @type {string | null} */ (null), positionMs: 0 };
  // A jump asked for just before Spotify dropped, or while it was down: the
  // reconnect starts there (the old player, going down, kept reporting its
  // old spot, so lastPlaying alone took the song back).
  let lastSeek = { at: 0, uri: /** @type {string | null} */ (null), positionMs: 0 };
  let droppedAt = 0;

  // The EQ's AUTO: tell it what's playing, so the song's (or its artist's)
  // own preset loads (eq_window.rs). Runs again once a local file's tags
  // bring its artist in.
  $effect(() => {
    const t = loadedTrack;
    if (!t) return;
    const song = t.isLocal ? `local:${t.path}` : (t.uri?.asString ?? null);
    const artist = (t.artist ?? "").split(",")[0].trim() || null;
    invoke("eq_track", { song, artist }).catch(() => {});
  });
  // Resume last session: the track + spot saved at the last exit. The playlist
  // cues that track at launch (see Playlist.maybeCueResume); its first play
  // continues from here.
  /** @type {string | null} */
  let resumeUri = untrack(() => playerSettings.resume?.uri ?? null);
  const resumeMs = untrack(() => playerSettings.resume?.position_ms ?? 0);
  let resumeTick = 0;
  let shadeActive = $state(initialWindowshadeActive());

  // The skin's shape for this window (REGION.TXT), redone when the skin, the
  // window's size (shade mode, another screen's scale) or its UI scale changes.
  let shapeTick = $state(0);
  onMount(() => {
    const redo = () => shapeTick++;
    window.addEventListener(SKIN_APPLIED, redo);
    window.addEventListener("resize", redo);
    return () => {
      window.removeEventListener(SKIN_APPLIED, redo);
      window.removeEventListener("resize", redo);
    };
  });
  $effect(() => {
    void shapeTick;
    const section = shadeActive ? "WindowShade" : "Normal";
    invoke("apply_skin_region", { section, scale: window.devicePixelRatio * REACTIVE_WINDOW_SIZE.zoom }).catch(() => {});
  });
  let shuffle = $state(false);
  // 0 = off, 1 = repeat all (restart playlist), 2 = repeat one (loop track)
  let repeat = $state(0);
  /**
   * @type {'nothing' | 'seeking' | 'volume-change' | 'balance-change'}
   */
  let uiInputState = $state("nothing");
  /**
   * @type {"unavailable" | "stopped" | "playing" | "paused"}
   */
  let playerState = $state("stopped");
  let numberDisplayHidden = $state(true);

  // Click the time to switch elapsed <-> remaining (classic Winamp). Remaining
  // shows a leading minus, which only fits the 2-digit field for single-digit
  // minutes, so longer remainders just drop the minus.
  let showRemaining = $state(false);
  // The readouts' room: three places for kbps (a lossless file's 1411 shows
  // as 1k4), two for kHz, right-aligned like Winamp's; nothing if unknown.
  /** @param {number | undefined} kbps */
  const lcdKbps = (kbps) =>
    !kbps ? "" : (kbps < 1000 ? String(kbps) : `${Math.floor(kbps / 1000)}k${Math.floor((kbps % 1000) / 100)}`).padStart(3, " ");
  /** @param {number | undefined} hz */
  const lcdKhz = (hz) => (!hz ? "" : String(Math.round(hz / 1000)).slice(0, 2).padStart(2, " "));

  const currentTime = $derived.by(() => {
    const dur = loadedTrack?.durationInMs ?? 0;
    if (showRemaining && dur > 0) {
      const { m, s } = durationToMMSS(Math.max(0, dur - seekPosition));
      return {
        m: m < 10 ? `-${m}` : m.toString().padStart(2, "0"),
        s: s.toString().padStart(2, "0"),
      };
    }
    const { m, s } = durationToMMSS(seekPosition);
    return { m: m.toString().padStart(2, "0"), s: s.toString().padStart(2, "0") };
  });

  // Windowshade seek bar: the thumb travels the track's 17px minus its own 3px.
  const shadeProgress = $derived(
    loadedTrack?.durationInMs
      ? Math.min(1, Math.max(0, seekPosition / loadedTrack.durationInMs))
      : 0,
  );
  /** @param {PointerEvent} e */
  function shadeSeek(e) {
    const duration = loadedTrack?.durationInMs;
    if (!duration) return;
    const rect = /** @type {HTMLElement} */ (e.currentTarget).getBoundingClientRect();
    const fraction = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    seek(fraction * duration);
  }
  // nothing loaded: the app and its version, where Winamp put its own
  let idleTitle = $state("Spotiamp+");
  getVersion()
    .then((version) => (idleTitle = `Spotiamp+ ${version}`))
    .catch(() => {});
  // Winamp's place in the playlist (the playlist window tells): the loaded
  // row, or the first one while nothing is loaded, as Winamp's playlist
  // always had one; its number goes before the title, as Winamp wrote it
  let titleRow = $state(/** @type {{ position: number, name: string, durationMs: number, loaded: boolean } | null} */ (null));
  const trackDisplayText = $derived.by(() => {
    if (loadedTrack) {
      const number = titleRow?.loaded ? `${titleRow.position}. ` : "";
      // a radio station has no length: just its song
      return loadedTrack.displayDuration
        ? `${number}${loadedTrack.displayName} (${loadedTrack.displayDuration})`
        : `${number}${loadedTrack.displayName}`;
    }
    if (titleRow && !titleRow.loaded && titleRow.name) {
      return titleRow.durationMs > 0
        ? `${titleRow.position}. ${titleRow.name} (${durationToString(titleRow.durationMs)})`
        : `${titleRow.position}. ${titleRow.name}`;
    }
    return idleTitle;
  });
  // The title in a font, Winamp 5's default, unless the pixel font of
  // Spotiamp+'s earlier versions is chosen (the playlist's menu): then the
  // skin's bitmap letters, as Winamp's "bitmap font for main title" had it
  const readPixelFont = () => {
    try {
      return localStorage.getItem("pixel-font") === "1";
    } catch {
      return false;
    }
  };
  let pixelFont = $state(readPixelFont());
  if (typeof window !== "undefined") {
    window.addEventListener("storage", (e) => {
      if (e.key === "skin-font" || e.key === "pixel-font") pixelFont = readPixelFont();
    });
  }
  const fontTitle = $derived(!pixelFont && winampPeAvailable());
  const stoppedOrUnavailable = $derived.by(() =>
    playerState == "stopped" || playerState == "unavailable",
  );
  const timeDisplayHidden = $derived.by(() =>
    stoppedOrUnavailable || (playerState == "paused" && numberDisplayHidden),
  );
  const volumeSpriteRow = $derived(Math.floor((volume / 100) * 27));
  // A short message in the ticker for a moment ("STOP AFTER CURRENT: ON").
  let tickerFlash = $state("");
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let tickerFlashTimer;
  /** Ctrl+C: the playing song's Spotify link, or the station's address. */
  async function copyCurrentLink() {
    const t = /** @type {any} */ (loadedTrack);
    let link = "";
    if (t?.isLocal) link = t.isStream ? t.path : "";
    else if (t?.uri?.asString) {
      const [, kind, id] = String(t.uri.asString).split(":");
      if (kind && id) link = `https://open.spotify.com/${kind}/${id}`;
    }
    if (!link) {
      flashTicker(t ? "YOUR OWN FILES HAVE NO SPOTIFY LINK" : "NOTHING PLAYING TO COPY", 2500);
      return;
    }
    try {
      await invoke("copy_text", { text: link });
      flashTicker(t.isStream ? "STATION ADDRESS COPIED" : "SPOTIFY LINK COPIED", 2000);
    } catch {
      flashTicker("COULDN'T COPY THE LINK", 2500);
    }
  }

  /** @param {string} text @param {number} [ms] how long it stays */
  function flashTicker(text, ms = 1800) {
    tickerFlash = text;
    clearTimeout(tickerFlashTimer);
    tickerFlashTimer = setTimeout(() => (tickerFlash = ""), ms);
  }

  // F: love (or unlove) the playing song; it's kept in the Library's Loved songs.
  async function toggleLoveCurrent() {
    if (controllerMode || !loadedTrack) return;
    if (loadedTrack.isLocal) {
      flashTicker("ONLY SPOTIFY SONGS CAN BE LOVED");
      return;
    }
    const uri = loadedTrack.uri?.asString;
    if (!uri) return;
    try {
      const loved = /** @type {string[]} */ (await invoke("get_loved"));
      const love = !loved.includes(uri);
      await invoke("set_loved", { uris: [uri], loved: love });
      flashTicker(love ? "LOVED - SEE LIBRARY: LOVED SONGS" : "UNLOVED");
    } catch {
      /* nothing to do */
    }
  }

  const tickerOverrideText = $derived.by(() => {
    if (tickerFlash) {
      return tickerFlash;
    } else if (uiInputState == "seeking") {
      return loadedTrack
        ? `SEEK TO: ${durationToString(sliderSeekPosition)}/${loadedTrack.displayDuration} (${Math.ceil((sliderSeekPosition / loadedTrack.durationInMs) * 100)}%)`
        : "NO TRACK LOADED";
    } else if (uiInputState == "volume-change") {
      return `VOLUME: ${volume}%`;
    } else if (uiInputState == "balance-change") {
      if (balance == 0) return "BALANCE: CENTER";
      return `BALANCE: ${Math.abs(balance)}% ${balance < 0 ? "LEFT" : "RIGHT"}`;
    }
  });

  function emitPreviousPressed() {
    // a local file walks the playlist even in controller mode
    if (controllerMode && !loadedTrack?.isLocal) {
      invoke("smtc_previous").catch(() => {});
      return;
    }
    // Walks the playlist (Spotify + local rows alike).
    emitWindowEvent("playerWindow", { PreviousPressed: null });
  }

  function emitNextPressed() {
    if (controllerMode && !loadedTrack?.isLocal) {
      invoke("smtc_next").catch(() => {});
      return;
    }
    emitWindowEvent("playerWindow", { NextPressed: null });
  }

  const controlButtons = [
    {
      label: "Previous",
      index: 0,
      width: undefined,
      click: emitPreviousPressed,
    },
    { label: "Play", index: 1, width: undefined, click: play },
    { label: "Pause", index: 2, width: undefined, click: pause },
    { label: "Stop", index: 3, width: undefined, click: stop },
    { label: "Next", index: 4, width: "22px", click: emitNextPressed },
  ];

  /**
   * @param {SpotifyTrack} track
   * @param {boolean} [playNow] start it even from stopped (a row was played:
   *   double-click, Enter, J). One message instead of "loaded" + "play", which
   *   made a playing player load the new track twice.
   */
  async function loadTrack(track, playNow = false) {
    // Switching to a Spotify track: stop any local file first so they don't
    // play over each other.
    if (loadedTrack?.isLocal) {
      stopLocalPoll();
      await invoke("local_stop").catch(() => {});
    }
    loadedTrack = track;
    if (playNow || playerState != "stopped") {
      playerState = "stopped";
      await play();
    }
  }

  async function play() {
    // Local file: its own engine (local_player.rs), same EQ + visualizer as the
    // Spotify path. Routed here per-track via `isLocal`, so the Spotify branches
    // below are untouched.
    if (loadedTrack?.isLocal) {
      // Stop closes the file in the engine, and play alone had nothing to
      // resume (stop, then play did nothing): open it again from the start.
      const reopen = playerState === "stopped";
      playerState = "playing";
      if (reopen) {
        setPosition(0);
        sliderSeekPosition = 0;
        await invoke("local_load", { path: loadedTrack.path }).catch(() => {});
        startLocalPoll();
      } else {
        await invoke("local_play").catch(() => {});
      }
      return;
    }
    if (controllerMode) {
      playerState = "playing"; // snappy UI; the SMTC poll corrects if refused
      await invoke("smtc_play").catch(() => {});
      return;
    }
    // Reaching the Spotify path with a non-local track: make sure no local file
    // is still playing underneath (e.g. the user started a Spotify song without
    // stopping the local one). local_stop is a no-op when nothing's loaded.
    stopLocalPoll();
    await invoke("local_stop").catch(() => {});
    if (playerState == "paused") {
      await invoke("play").catch(handleError);
    } else if (loadedTrack) {
      // Resume last session: the first play of the track cued at launch
      // continues from the saved spot (same load + seek as a device switch).
      const startMs =
        resumeUri && loadedTrack.uri?.asString === resumeUri ? resumeMs : 0;
      resumeUri = null;
      setPosition(startMs);
      sliderSeekPosition = startMs;
      playerState = loadedTrack.unavailable ? "unavailable" : "playing";

      if (playerState == "unavailable") {
        await invoke("stop").catch(handleError);
      } else {
        // Start at the resume spot as part of the load: a seek sent while the
        // track is still loading makes librespot load it all over again.
        await requestSpotifyLoad(loadedTrack?.uri.asString, startMs);
      }
    }
  }

  // Skipping fast (B B B B): load only the song you stop on. Every load asks
  // Spotify for that song's key, and a burst of them gets refused for a while
  // ("audio key error"), leaving later songs silent. A single press still
  // loads at once; presses in quick succession wait until they stop.
  let lastLoadAt = 0;
  // After Spotify refuses a key for asking too often (code 2), no new song is
  // asked for until its wait is over: each ask in between would only stretch
  // the limit (the idea of librespot #1844, done here since it isn't merged).
  let keyBackoffUntil = 0;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let pendingLoad;
  /** @param {string} uri @param {number} positionMs */
  async function requestSpotifyLoad(uri, positionMs) {
    clearTimeout(pendingLoad);
    const now = performance.now();
    const hold = keyBackoffUntil - now;
    if (hold > 0) {
      flashTicker(`WAITING FOR SPOTIFY, ${Math.ceil(hold / 1000)} S`, Math.min(hold, 4000));
      pendingLoad = setTimeout(() => {
        if (loadedTrack?.isLocal || loadedTrack?.uri?.asString !== uri) return;
        if (playerState != "playing" && playerState != "paused") return;
        lastLoadAt = performance.now();
        invoke("load_track", { uri, positionMs, play: playerState == "playing" }).catch(handleError);
      }, hold);
      return;
    }
    const burst = now - lastLoadAt < 600;
    lastLoadAt = now;
    if (!burst) {
      await invoke("load_track", { uri, positionMs }).catch(handleError);
      return;
    }
    pendingLoad = setTimeout(() => {
      // a newer choice (or a local file / stop) took over meanwhile
      if (loadedTrack?.isLocal || loadedTrack?.uri?.asString !== uri) return;
      if (playerState != "playing" && playerState != "paused") return;
      lastLoadAt = performance.now();
      // paused while it waited: load it paused, so play resumes this song
      invoke("load_track", { uri, positionMs, play: playerState == "playing" }).catch(handleError);
    }, 450);
  }

  // Listening history (history.rs → Library ▸ Recently played / Most played).
  // A play counts after 30 s, or half of a short track, the usual scrobbling
  // rule; if it keeps going, the longer listening time is noted when it ends.
  // Kept on this computer only. Not in Free Mode (the Spotify app plays there).
  let playLog = { key: "", startedAt: 0, ms: 0, loggedMs: 0 };
  function historyTick() {
    if (controllerMode) return;
    const key = !loadedTrack || loadedTrack.isStream
      ? ""
      : loadedTrack.isLocal
        ? `local:${loadedTrack.path}`
        : (loadedTrack.uri?.asString ?? "");
    if (key !== playLog.key) {
      finishPlay();
      playLog = { key, startedAt: Date.now(), ms: 0, loggedMs: 0 };
    }
    if (!key || playerState != "playing") return;
    playLog.ms += 1000;
    const duration = loadedTrack?.durationInMs || 0;
    if (!playLog.loggedMs && (playLog.ms >= 30000 || (duration > 0 && playLog.ms >= duration / 2))) {
      playLog.loggedMs = playLog.ms;
      invoke("history_add", {
        entry: {
          uri: key,
          title: loadedTrack?.name ?? "",
          artist: loadedTrack?.artist ?? "",
          at: playLog.startedAt,
          ms: playLog.ms,
        },
      }).catch(() => {});
    } else if (playLog.loggedMs && playLog.ms - playLog.loggedMs >= 60000) {
      // note the time listened each minute too, so quitting mid-song (or a
      // long mix) still counts it for the stats
      finishPlay();
    }
  }
  // On-screen display (osd.rs, opt-in): the song, once, when a new one starts
  // playing. Rust ignores the call unless it's switched on.
  let osdKey = "";
  function osdTick() {
    if (controllerMode || !loadedTrack || playerState != "playing") return;
    const key = loadedTrack.isLocal ? `local:${loadedTrack.path}` : (loadedTrack.uri?.asString ?? "");
    if (!key || key === osdKey) return;
    osdKey = key;
    invoke("osd_show", {
      title: loadedTrack.name ?? "",
      artist: loadedTrack.artist ?? "",
      art: loadedTrack.isLocal ? null : (loadedTrack.albumArt ?? null),
    }).catch(() => {});
  }
  // Last.fm (lastfm.rs, once signed in from the menu): "now playing" when a
  // song starts, and the scrobble once half of it or 4 minutes has played, as
  // Last.fm asks; songs under 30 s don't count. Rust does nothing unless
  // you're signed in with scrobbling on. Songs only: not a radio station, not
  // a file without an artist, and not in Free Mode (the Spotify app plays
  // there, and it can scrobble by itself).
  let lastfmLog = { key: "", startedAt: 0, ms: 0, nowSent: false, scrobbled: false, at: 0 };
  function lastfmTick() {
    if (controllerMode) return;
    const key = !loadedTrack || loadedTrack.isStream
      ? ""
      : loadedTrack.isLocal
        ? `local:${loadedTrack.path}`
        : (loadedTrack.uri?.asString ?? "");
    // the same song from the start again after a good while of it (repeat
    // one, or played again): a new listen, as Spotify counts it. Not a resume
    // after a dropped connection, nor a jump back a little.
    const at = seekPosition;
    const again = key === lastfmLog.key && lastfmLog.ms >= 30000 && at < 5000 && lastfmLog.at > at + 25000;
    if (key !== lastfmLog.key || again) {
      lastfmLog = { key, startedAt: Date.now(), ms: 0, nowSent: false, scrobbled: false, at };
    }
    lastfmLog.at = at;
    if (!key || playerState != "playing" || !loadedTrack?.artist || !loadedTrack?.name) return;
    lastfmLog.ms += 1000;
    const duration = loadedTrack.durationInMs || 0;
    const play = {
      artist: loadedTrack.artist,
      track: loadedTrack.name,
      album: loadedTrack.album ?? "",
      duration_ms: Math.round(duration),
      started_at: lastfmLog.startedAt,
    };
    if (!lastfmLog.nowSent) {
      lastfmLog.nowSent = true;
      invoke("lastfm_now_playing", { play }).catch(() => {});
    }
    if (!lastfmLog.scrobbled && duration > 30000 && lastfmLog.ms >= Math.min(duration / 2, 240000)) {
      lastfmLog.scrobbled = true;
      invoke("lastfm_scrobble", { play }).catch(() => {});
    }
  }
  function finishPlay() {
    if (playLog.loggedMs && playLog.ms - playLog.loggedMs >= 10000) {
      playLog.loggedMs = playLog.ms;
      invoke("history_extend", { at: playLog.startedAt, ms: playLog.ms }).catch(() => {});
    }
  }

  // Resume last session: remember the Spotify track and spot (every 10 s of
  // playback, and on pause / stop) so the next launch can cue it.
  /** @param {number} [ms] */
  function saveResumePoint(ms = seekPosition) {
    if (controllerMode || !loadedTrack || loadedTrack.isLocal || loadedTrack.unavailable) return;
    const uri = loadedTrack.uri?.asString;
    if (!uri) return;
    invoke("set_resume_point", {
      uri,
      index: playlistPos.index || 0,
      positionMs: Math.max(0, Math.round(ms || 0)),
    }).catch(() => {});
  }

  async function pause() {
    // a radio station can't wait for us: pausing one stops it, and play
    // connects again, live
    if (loadedTrack?.isStream) return stop();
    if (loadedTrack?.isLocal) {
      playerState = "paused";
      await invoke("local_pause").catch(() => {});
      return;
    }
    if (controllerMode) {
      playerState = "paused";
      await invoke("smtc_pause").catch(() => {});
      return;
    }
    if (playerState == "playing") {
      playerState = "paused"; // To make the UI a bit snappier
      saveResumePoint();
      await invoke("pause").catch(handleError);
    }
  }

  async function stop() {
    if (loadedTrack?.isLocal) {
      setPosition(0);
      sliderSeekPosition = 0;
      playerState = "stopped";
      await invoke("local_stop").catch(() => {});
      return;
    }
    if (controllerMode) {
      // The official Spotify app has no real "stop" — pause is the honest map.
      playerState = "paused";
      await invoke("smtc_pause").catch(() => {});
      return;
    }
    saveResumePoint(0); // stopped: next launch cues this track from the start
    setPosition(0);
    sliderSeekPosition = 0;
    playerState = "stopped"; // To make the UI a bit snappier
    await invoke("stop").catch(handleError);
  }

  // The audio-output device was changed (from the playlist menu), which rebuilds
  // the player on a fresh sink. Reload the current track on the new device at the
  // same spot so the switch is heard without the user pressing play again.
  // Spotify refusing songs (songRefused): how long to wait before asking
  // again, the timer, and whether Free Mode was offered this run. By the
  // reason Spotify gave (lib.rs LAST_KEY_CODE; librespot #1844): code 2 is a
  // rate limit that passes within about a minute when asked again after
  // waits, code 1 comes for every song of some accounts and waiting doesn't
  // clear it, so the way round is offered at once.
  /** @param {number} code */
  const refusedWaits = (code) =>
    code === 2 ? [3000, 5000, 10000, 10000, 10000, 10000, 10000] : code === 1 ? [3000] : [3000, 5000, 10000];
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let refusedTimer;
  let freeModeOffered = false;
  /** Spotify refused songs this run: once Soloist is on, the song is asked of it */
  let refusedThisRun = false;
  /**
   * Spotify keeps refusing: Spotify Soloist offered, which plays the songs in
   * Spotiamp+ itself (set up once, or just turned on when it is); Free Mode
   * named as the other way. Only those it happens to ever see this.
   * @param {boolean} played whether a song played before, this run
   * @param {number} code why Spotify said it refused (1: the account, 2: too many asks)
   */
  async function offerFreeMode(played, code) {
    freeModeOffered = true;
    // (from now on the right-click menu has Spotify Soloist too)
    try {
      localStorage.setItem("soloist-relevant", "1");
    } catch {}
    const why =
      code === 1
        ? "Spotify says it's this account: it does this to some accounts, mostly newer ones, in every app " +
          "built on librespot, the engine Spotiamp+ plays with, and waiting doesn't clear it. It isn't your " +
          "internet, your settings or your Premium."
        : played
          ? "Songs played fine a moment ago, so this is Spotify holding back for a while after many " +
            "requests. It usually passes in a few minutes."
          : "No song has played yet this time. Spotify does this to some accounts, mostly newer ones, in " +
            "every app built on librespot, the engine Spotiamp+ plays with. With an older account it's " +
            "usually Spotify holding back after many requests: closing Spotiamp+ for 10 to 15 minutes " +
            "often clears it. It isn't your internet, your settings or your Premium.";
    const s = /** @type {any} */ (await invoke("soloist_status").catch(() => null));
    const ready = !!(s?.installed && s?.has_key && s?.paired);
    // Spotify said it's the account, and Soloist is set up: nothing to ask,
    // the songs go through Soloist (it stays on in later runs too).
    if (code === 1 && ready) {
      await invoke("soloist_set_mode", { on: true }).catch(() => {});
      retryThroughSoloist();
      flashTicker("SPOTIFY KEEPS THIS ACCOUNT FROM LIBRESPOT: PLAYING THROUGH SOLOIST", 6000);
      return;
    }
    const soloistLabel = ready ? "Play through Soloist" : "Set up Soloist";
    const choice = await message(
      "Spotify keeps refusing to send this account's songs to Spotiamp+.\n\n" +
        why +
        (ready
          ? "\n\nSpotify Soloist is set up and plays them right here. Or Free Mode: Spotiamp+ drives the Spotify app and stays its Winamp face."
          : "\n\nTwo ways that work: Spotify Soloist, Spotify's own player, plays them right here in Spotiamp+ " +
            "(it needs Premium and a key you make on Spotify's developer site; a couple of minutes to set up). " +
            "Or Free Mode: Spotiamp+ drives the Spotify app and stays its Winamp face."),
      { title: "Spotiamp+", kind: "warning", buttons: { yes: soloistLabel, no: "Free Mode", cancel: "Not now" } },
    ).catch(() => "Not now");
    if (choice === soloistLabel || choice === "Yes") {
      if (ready) {
        await invoke("soloist_set_mode", { on: true }).catch(() => {});
        retryThroughSoloist();
      } else {
        invoke("show_soloist_setup").catch(() => {});
      }
    } else if (choice === "Free Mode" || choice === "No") {
      await invoke("enter_controller_mode").catch(() => {});
      await relaunch().catch(() => {});
    }
  }
  /** The refused song again, now that Soloist plays them. */
  function retryThroughSoloist() {
    clearTimeout(refusedTimer);
    const uri = loadedTrack && !loadedTrack.isLocal ? loadedTrack.uri?.asString : null;
    if (uri) invoke("load_track", { uri, positionMs: 0, play: true }).catch(() => {});
  }

  /** The Spotify song last picked up again on a rebuilt player, and how. */
  let lastReapply = /** @type {{ uri: string, positionMs: number, play: boolean } | null} */ (null);
  let lastReapplyAt = 0;
  async function reapplyAfterDeviceChange() {
    if (!loadedTrack || loadedTrack.unavailable) return;
    const wasPlaying = playerState === "playing";
    const position = Math.max(0, Math.round(seekPosition));
    // A local file: open it again (its stream picks the new device) at the
    // same spot, still paused if it was.
    if (loadedTrack.isLocal) {
      if (playerState === "stopped") return;
      await invoke("local_load", { path: loadedTrack.path }).catch(() => {});
      await invoke("local_seek", { positionMs: position }).catch(() => {});
      if (!wasPlaying) await invoke("local_pause").catch(() => {});
      return;
    }
    // Free Mode mirrors the Spotify app, which follows the device itself
    if (controllerMode) return;
    // One load, at the same spot, already paused if it was paused. (It used
    // to be load + seek + pause: the seek made librespot load the track twice
    // and the pause let a moment of sound through.)
    lastReapply = { uri: loadedTrack.uri.asString, positionMs: position, play: wasPlaying };
    lastReapplyAt = Date.now();
    await invoke("load_track", lastReapply).catch(() => {});
  }

  /**
   * @param {number} positionMs
   */
  async function seek(positionMs) {
    // the backend command wants an integer u32; the interpolated position is a
    // float, so round before sending (otherwise Tauri rejects the call)
    positionMs = Math.round(positionMs);
    if (loadedTrack?.isStream) return; // live: nowhere to jump to
    // To make the UI a bit snappier and to not glitch between new and old value
    setPosition(positionMs);
    sliderSeekPosition = positionMs;
    if (loadedTrack?.isLocal) {
      await invoke("local_seek", { positionMs }).catch(() => {});
    } else if (controllerMode) {
      await invoke("smtc_seek", { positionMs }).catch(() => {});
    } else {
      lastSeek = { at: Date.now(), uri: loadedTrack?.uri?.asString ?? null, positionMs };
      await invoke("seek", {
        positionMs,
      }).catch(handleError);
      checkSeek(positionMs);
    }
    // jump the Discord progress bar to the new position too
    pushDiscordPresence();
  }

  // Now and then a jump made just as a song starts doesn't take (the stream
  // isn't that far along yet, and librespot only logs it): if the song is
  // still nowhere near there a moment later, it's asked once more.
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let seekCheck;
  /** @param {number} positionMs */
  function checkSeek(positionMs) {
    clearTimeout(seekCheck);
    const uri = loadedTrack?.uri?.asString;
    seekCheck = setTimeout(() => {
      if (!uri || loadedTrack?.uri?.asString !== uri || playerState !== "playing") return;
      const now = positionAnchorMs + (performance.now() - positionAnchorAt);
      if (Math.abs(now - positionMs) < 4000) return;
      invoke("log_frontend_error", { window: "player", message: `a jump to ${positionMs} ms didn't take (at ${Math.round(now)} ms): asked again` }).catch(() => {});
      invoke("seek", { positionMs }).catch(() => {});
    }, 2000);
  }

  // --- local files ---------------------------------------------------------
  // Play a file off disk through local_player.rs. Modelled on the SMTC path: a
  // plain loadedTrack object plus a poll for position and end-of-track, since a
  // local file has no librespot event channel.
  let localPollTimer = /** @type {ReturnType<typeof setInterval> | null} */ (null);
  // Local files live in the playlist as LocalRows (playlist.svelte.js); playing
  // one sends a LocalTrackLoaded event here and we run it through the local
  // engine. The playlist is the queue — next/previous and end-of-track walk it
  // exactly like Spotify rows, so there's nothing to track here.
  /**
   * @param {string} path
   * @param {any} [meta]
   */
  async function loadLocalFile(path, meta) {
    // Only one source plays at a time — silence Spotify/SMTC before starting.
    if (loadedTrack && !loadedTrack.isLocal) {
      await invoke(controllerMode ? "smtc_pause" : "stop").catch(() => {});
    }
    const base = path.split(/[\\/]/).pop() ?? path;
    const isStream = /^https?:\/\//i.test(path);
    // a station by its name until it says which song it's on
    const stationName = isStream ? meta?.station || meta?.name || base : "";
    reconnects = 0;
    loadedTrack = /** @type {any} */ ({
      isLocal: true,
      isStream,
      stationName,
      path,
      name: isStream ? stationName : (meta?.name ?? base),
      artist: meta?.artist ?? "",
      album: meta?.album ?? "",
      albumArt: null,
      durationInMs: meta?.durationInMs ?? 0,
      sampleRate: meta?.sampleRate ?? 0,
      kbps: meta?.kbps ?? 0,
      displayName: isStream ? stationName : (meta?.displayName ?? base),
      displayDuration: durationToString(meta?.durationInMs ?? 0),
      unavailable: false,
    });
    setPosition(0);
    sliderSeekPosition = 0;
    playerState = "playing";
    await invoke("local_load", { path }).catch(() => {});
    startLocalPoll();
    if (isStream) return; // a station's names come as it plays
    // Fill in real names from the file's tags (title/artist/duration), so the
    // display isn't just the filename. Fire-and-forget; guard against the user
    // having switched tracks by the time it resolves.
    invoke("local_metadata", { path })
      .then((m) => {
        const t = /** @type {any} */ (m);
        if (!t || loadedTrack?.path !== path) return;
        const name = t.title || loadedTrack.name;
        const artist = t.artist || loadedTrack.artist || "";
        const durationInMs = t.duration_ms || loadedTrack.durationInMs || 0;
        loadedTrack = /** @type {any} */ ({
          ...loadedTrack,
          name,
          artist,
          album: t.album || loadedTrack.album,
          durationInMs,
          displayName: artist ? `${artist} - ${name}` : name,
          displayDuration: durationToString(durationInMs),
        });
      })
      .catch(() => {});
  }

  // A station that drops (the network, its server) is tried again a few
  // times, a little longer apart each time, before the playlist moves on,
  // as Winamp does. Back to none once it plays again.
  let reconnects = 0;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let reconnectTimer;
  function reconnectStation() {
    if (!loadedTrack?.isStream || reconnects >= 3) return false;
    reconnects++;
    flashTicker(`RECONNECTING (${reconnects}/3)`);
    const path = loadedTrack.path;
    clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(() => {
      if (loadedTrack?.path !== path || playerState !== "playing") return;
      invoke("local_load", { path }).catch(() => {});
    }, 2000 * reconnects);
    return true;
  }

  // A station whose sound has come out for a few seconds really plays: its
  // reconnect tries start over, and it's one of your stations now (the
  // Library's Radio). Connecting isn't enough: a server can take the
  // connection and send nothing, which would have it tried forever.
  function stationPlays() {
    reconnects = 0;
    if (!loadedTrack || loadedTrack.remembered) return;
    loadedTrack = /** @type {any} */ ({ ...loadedTrack, remembered: true });
    invoke("radio_remember", {
      station: { url: loadedTrack?.path ?? "", name: loadedTrack?.stationName || "", bitrate: loadedTrack?.kbps || 0 },
    }).catch(() => {});
  }

  function startLocalPoll() {
    if (localPollTimer) return;
    localPollTimer = setInterval(async () => {
      if (!loadedTrack?.isLocal) return stopLocalPoll();
      // Fill duration in once the decoder reports it (containers vary).
      if (!loadedTrack.durationInMs) {
        const dur = await invoke("local_duration").catch(() => 0);
        if (dur) {
          loadedTrack.durationInMs = dur;
          loadedTrack.displayDuration = durationToString(dur);
        }
      }
      if (playerState === "playing") {
        const pos = await invoke("local_position").catch(() => 0);
        setPosition(pos);
        sliderSeekPosition = pos;
        if (loadedTrack?.isStream && pos >= 3000) stationPlays();
      }
      const events = await invoke("local_take_events").catch(() => []);
      // Unit enum variants serialise as their name string ("EndOfTrack");
      // struct variants as an object ({ Failed: { path, reason } }).
      for (const ev of events) {
        if (ev === "EndOfTrack") {
          // a station that dropped: tried again first
          if (reconnectStation()) continue;
          // the playlist decides what's next (repeat one, stop after current,
          // autoplay) the same way it does when a Spotify track ends
          emitWindowEvent("playerWindow", { TrackEnded: null });
        } else if (ev && ev.Failed && reconnects > 0 && !/answered (HTTP\/\S+ )?4\d\d/.test(ev.Failed.reason ?? "") && reconnectStation()) {
          // a station still not back: another try (not one that's gone)
          continue;
        } else if (ev && ev.Failed) {
          // A file that couldn't be opened/decoded used to stop silently with
          // no clue why. Stop cleanly, log it, and tell the user the reason so a
          // failure is diagnosable instead of looking like nothing happened.
          playerState = "stopped";
          const reason = ev.Failed?.reason ?? "unknown error";
          console.warn("Local playback failed:", reason, ev.Failed?.path);
          const what = loadedTrack?.isStream ? "This station" : "This file";
          handleError(`${what} couldn't be played.\n\n${reason}`);
          // a station whose server turned us away: not offered in the guide again
          if (loadedTrack?.isStream && /answered (HTTP\/\S+ )?4\d\d/.test(reason)) {
            invoke("radio_unplayable", { url: loadedTrack.path }).catch(() => {});
          }
        } else if (ev && ev.StreamInfo && loadedTrack?.isStream) {
          // a station said its name, or moved on to another song
          const { station, title, kbps, sample_rate } = ev.StreamInfo;
          // its name: the guide's (or the one it was kept with); a pasted
          // link's server until the station says its own
          const host = (() => {
            try {
              return new URL(loadedTrack.path ?? "").host;
            } catch {
              return "";
            }
          })();
          const known = loadedTrack.stationName && loadedTrack.stationName !== host;
          if (title && title !== loadedTrack.songTitle) {
            radioSongAt = seekPosition;
            // the song a station is in the middle of when tuned in started
            // who knows when: its words wait for a click on the line sung
            radioSongTimed = seekPosition > 5000;
          }
          const stationName = (known ? loadedTrack.stationName : station || loadedTrack.stationName) || "";
          loadedTrack = /** @type {any} */ ({
            ...loadedTrack,
            name: title || stationName,
            artist: title ? stationName : "",
            songTitle: title,
            stationName,
            kbps: kbps || loadedTrack.kbps,
            sampleRate: sample_rate || loadedTrack.sampleRate,
            displayName: title && stationName ? `${title} (${stationName})` : title || stationName,
          });
          emitWindowEvent("playerWindow", { StreamInfo: { path: loadedTrack?.path ?? "", station, title } });
        }
      }
    }, 250);
  }
  function stopLocalPoll() {
    if (localPollTimer) {
      clearInterval(localPollTimer);
      localPollTimer = null;
    }
  }

  // File / folder pickers (O / Shift+O). The paths go to the playlist window,
  // which adds them as rows and starts the first — same path as the playlist's
  // own "Add local file(s)" menu, so local files always land in the list.
  async function openLocalFiles() {
    const paths = /** @type {string[]} */ (
      await invoke("local_pick_files").catch(() => [])
    );
    if (paths?.length) emitWindowEvent("playerWindow", { AddLocalFiles: paths });
  }
  async function openLocalFolder() {
    const paths = /** @type {string[]} */ (
      await invoke("local_pick_folder").catch(() => [])
    );
    if (paths?.length) emitWindowEvent("playerWindow", { AddLocalFiles: paths });
  }

  // In controller mode the spectrum comes from the system-audio loopback
  // (loopback.rs) instead of the librespot sink.
  const visualizer = new Visualizer(
    controllerMode ? "loopback_spectrum" : "take_latest_spectrum",
  );
  $effect(() => {
    if (playerState != "playing") {
      visualizer.stop(stoppedOrUnavailable);
    } else {
      visualizer.start();
    }
  });

  $effect(() => {
    // No player backend exists in controller mode — the sliders stay visual.
    if (!controllerMode) invoke("set_volume", { volume });
    // local files play through their own engine (in Free Mode too)
    invoke("local_set_volume", { volume }).catch(() => {});
  });

  // Right-click opens the app menu here too, like Winamp's main window. The
  // playlist window builds it (the settings it ticks live there) and shows it
  // at the pointer over this window.
  /** @param {MouseEvent} e */
  function openMainMenu(e) {
    e.preventDefault();
    emitWindowEvent("playerWindow", { MenuRequested: null });
  }

  // Mouse wheel anywhere on the main window changes the volume, like Winamp:
  // 2% a notch, with "VOLUME: n%" in the ticker for a moment. Touchpads send
  // many small deltas, so they're summed until a notch's worth has built up.
  let wheelVolumeDelta = 0;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let wheelVolumeTimer;
  /** @param {WheelEvent} e */
  function onWheelVolume(e) {
    if (e.ctrlKey) return;
    e.preventDefault();
    wheelVolumeDelta += e.deltaMode == WheelEvent.DOM_DELTA_PIXEL ? e.deltaY / 100 : e.deltaY / 3;
    const notches = Math.trunc(wheelVolumeDelta);
    if (notches === 0) return;
    wheelVolumeDelta -= notches;
    volume = Math.min(100, Math.max(0, volume - notches * 2));
    if (uiInputState == "nothing" || uiInputState == "volume-change") {
      uiInputState = "volume-change";
      clearTimeout(wheelVolumeTimer);
      wheelVolumeTimer = setTimeout(() => {
        if (uiInputState == "volume-change") uiInputState = "nothing";
      }, 1000);
    }
  }

  // snap the balance to centre when it's close, like Winamp's detent
  const balanceRow = $derived(Math.round((Math.abs(balance) / 100) * 27));
  $effect(() => {
    if (!controllerMode) invoke("set_balance", { balance: balance / 100 });
    invoke("local_set_balance", { balance: balance / 100 }).catch(() => {});
  });

  $effect(() => {
    if (uiInputState != "seeking") {
      sliderSeekPosition = seekPosition;
    }
  });

  $effect(() => {
    invoke("set_playlist_window_visible", {
      visible: showPlaylist,
    }).catch(handleError);
  });

  $effect(() => {
    invoke("set_eq_window_visible", {
      visible: showEq,
    }).catch(handleError);
  });

  // Windowshade: the player collapses to the classic 275x14 title bar. The
  // layout's size effect picks the new height up and resizes the OS window.
  $effect(() => {
    invoke("set_windowshade", { active: shadeActive });
    REACTIVE_WINDOW_SIZE.setSize(275, shadeActive ? 14 : 116);
  });

  // Discord Rich Presence. Only shown while actually playing; pausing/stopping/
  // idling clears it, so Discord never keeps counting elapsed time past the
  // song. Re-anchored on track/state change AND on seek (so the progress bar
  // jumps with you) — but NOT every ticker second.
  // Windows media session: what the headset buttons talk to, and what the
  // panel behind the volume keys shows. The status has to be truthful —
  // Windows routes media keys to whichever app most recently reported playing,
  // so claiming to play while idle would quietly take the keys from whatever
  // the user is actually listening to.
  function pushMediaSession() {
    const track = loadedTrack;
    if (track?.name) {
      invoke("smtc_set_track", {
        title: track.name,
        artist: track.artist ?? "",
        album: track.album ?? "",
      }).catch(() => {});
    }
    if (!track?.name || playerState === "stopped") {
      invoke("smtc_set_stopped").catch(() => {});
    } else {
      invoke("smtc_set_playing", { playing: playerState === "playing" }).catch(() => {});
    }
  }

  // When the station named the song playing now (its lyrics are timed from there).
  let radioSongAt = 0;
  // Whether that's known: not for the song playing at tune-in, until a click
  // on the line being sung in the Lyrics window.
  let radioSongTimed = false;
  /**
   * An own song or a radio song, by name, for its lyrics from LRCLIB (0.7.9):
   * a file's tags, or a station's "Artist - Title". In Free Mode the Spotify
   * app's song too, by the names it gives Windows. Null for a Spotify song we
   * play (Spotify's own lyrics) and for anything without both names.
   */
  function lyricsSong() {
    const t = loadedTrack;
    if (controllerMode && t && !t.isLocal) {
      return t.artist && t.name
        ? { key: `app:${t.artist} - ${t.name}`, artist: t.artist, title: t.name, durationMs: t.durationInMs ?? 0, live: false }
        : null;
    }
    if (!t?.isLocal) return null;
    if (t.isStream) {
      const m = /^(.+?)\s+-\s+(.+)$/.exec(t.songTitle ?? "");
      return m
        ? { key: `radio:${t.songTitle}`, artist: m[1].trim(), title: m[2].trim(), durationMs: 0, live: true, timed: radioSongTimed }
        : null;
    }
    if (!t.artist || !t.name) return null;
    return { key: `file:${t.path ?? t.name}`, artist: t.artist, title: t.name, durationMs: t.durationInMs ?? 0, live: false };
  }

  function pushDiscordPresence() {
    const track = loadedTrack;
    if (playerState !== "playing" || !track?.name) {
      invoke("clear_discord_activity").catch(() => {});
      return;
    }
    // a radio station: its song (or its name), then that it's radio and which
    const radio = !!track.isStream;
    invoke("set_discord_activity", {
      name: track.name,
      artist: track.artist,
      state: radio ? (track.songTitle && track.stationName ? `📻 ${track.stationName}` : "📻 Radio station") : null,
      album: radio ? (track.songTitle ? "Radio station" : "") : track.album || (track.isLocal ? "Local file" : ""),
      albumArt: track.albumArt ?? null,
      playlistIndex: playlistPos.index,
      playlistLength: playlistPos.length,
      elapsedMs: Math.round(seekPosition),
      durationMs: Math.round(track.durationInMs ?? 0),
      playing: true,
    }).catch(() => {});
  }
  $effect(() => {
    loadedTrack;
    playerState;
    untrack(pushMediaSession);
    untrack(pushDiscordPresence);
  });

  // A modern skin's window (routes/modern) shows what this player does: the
  // song (its artist and album too), where it is, play state, volume,
  // balance, kbps and kHz, shuffle and repeat. Sent on every change, and
  // each second for the time.
  function emitSkinState() {
    const local = loadedTrack?.isLocal;
    emitWindowEvent("skinState", {
      title: loadedTrack?.displayName ?? "",
      artist: loadedTrack?.artist ?? "",
      album: loadedTrack?.album ?? "",
      positionMs: Math.max(0, Math.round(seekPosition || 0)),
      durationMs: loadedTrack?.durationInMs ?? 0,
      state: playerState === "playing" ? "playing" : playerState === "paused" ? "paused" : "stopped",
      volume,
      balance,
      kbps: loadedTrack ? (local ? (loadedTrack.kbps ?? 0) : 320) : 0,
      khz: loadedTrack ? Math.round((local ? (loadedTrack.sampleRate ?? 0) : 44100) / 1000) : 0,
      shuffle,
      repeat,
      // the cover, where Spotify gives one
      art: loadedTrack && !local ? (loadedTrack.albumArt ?? null) : null,
    });
  }
  $effect(() => {
    // read so a change to any of them sends it again
    void [loadedTrack, playerState, volume, balance, shuffle, repeat];
    untrack(emitSkinState);
  });

  // The playlist window owns the actual next/previous navigation, so push the
  // shuffle/repeat toggles over to it whenever they change.
  $effect(() => {
    emitWindowEvent("playerWindow", { ShuffleChanged: shuffle });
  });
  $effect(() => {
    emitWindowEvent("playerWindow", { RepeatChanged: repeat });
  });

  // Controller mode: mirror the official Spotify app once a second. The data
  // is poured into the same state the normal player uses (loadedTrack,
  // playerState, seek position), so the ticker, time display, seek bar and
  // windowshade all just work without their own controller branches.
  onMount(() => {
    if (!controllerMode) return;
    const poll = async () => {
      const np = await invoke("smtc_now_playing").catch(() => null);
      // A local file has the player, playing, paused or stopped (Play starts
      // it again), until the Spotify app starts playing over it. Stopped, it
      // used to be dropped at once, so Play after Stop had no song to play.
      if (loadedTrack?.isLocal) {
        if (playerState === "playing" || !np?.playing) return;
        stopLocalPoll();
        await invoke("local_stop").catch(() => {});
      }
      if (!np?.available || !np.title) {
        playerState = "stopped";
        loadedTrack = undefined;
        return;
      }
      const trackChanged =
        np.title !== loadedTrack?.name || np.artist !== loadedTrack?.artist;
      if (trackChanged) {
        loadedTrack = /** @type {any} */ ({
          name: np.title,
          artist: np.artist,
          album: np.album,
          albumArt: null,
          durationInMs: np.duration_ms,
          displayName: `${np.artist} - ${np.title}`,
          displayDuration: durationToString(np.duration_ms),
          unavailable: false,
        });
      }
      const stateChanged = (playerState === "playing") !== np.playing;
      playerState = np.playing ? "playing" : "paused";
      // The local clock ticks smoothly between polls; only re-anchor it when
      // something real happened (new track, play/pause, or an external seek —
      // seen as a drift the local clock can't have produced). Re-anchoring on
      // every poll made the counter stutter and leap.
      const drift = Math.abs(np.position_ms - seekPosition);
      if (
        uiInputState != "seeking" &&
        (trackChanged || stateChanged || !np.playing || drift > 2000)
      ) {
        setPosition(np.position_ms);
      }
    };
    poll();
    const smtcInterval = setInterval(poll, 1000);
    return () => clearInterval(smtcInterval);
  });

  onMount(() => {
    // Reopen the aux windows (library / visualizer / lyrics) that were open at
    // last exit. Done here — after the player webview is up — through the same
    // show commands the buttons use, so it never touches the fragile init-time
    // window creation. The short delay lets the player settle first (its launch
    // safeguard repositions it at ~700ms if it came up off-screen) before the
    // aux windows anchor to it; each restores its own saved geometry anyway.
    const reopenCmd = /** @type {Record<string, string>} */ ({
      library: "set_library_window_visible",
      visualizer: "set_visualizer_window_visible",
      lyrics: "set_lyrics_window_visible",
      art: "set_art_window_visible",
      stats: "set_stats_window_visible",
    });
    const reopenTimer = setTimeout(() => {
      // the llama, unless it's been switched off
      invoke("mascot_show").catch(() => {});
      invoke("windows_to_reopen")
        .then((labels) => {
          for (const label of /** @type {string[]} */ (labels) ?? []) {
            const cmd = reopenCmd[label];
            if (cmd) invoke(cmd, { visible: true }).catch(() => {});
          }
        })
        .catch(() => {});
    }, 900);
    // First run of a new version: show what's new once (after the windows
    // above are back, so it opens on top of them).
    const whatsNewTimer = setTimeout(() => {
      invoke("check_whats_new").catch(() => {});
    }, 2500);

    // Tick seek position and blink number display
    const tickerInterval = setInterval(() => {
      if (playerState == "paused") {
        numberDisplayHidden = !numberDisplayHidden;
      } else if (playerState != "unavailable") {
        seekPosition =
          positionAnchorMs + (performance.now() - positionAnchorAt);
      }
      // The Spotify uri to show lyrics/art for. A local file has none, and
      // currentTrackUri still holds the last Spotify track then, so send null
      // rather than let those windows show the previous song's words/cover.
      const nowUri = loadedTrack?.isLocal ? null : currentTrackUri;
      // feed the lyrics window the current track + position each tick; it
      // interpolates locally between ticks for smooth line highlighting. An
      // own song or a radio song goes by its name (lyrics from LRCLIB); a
      // radio song's time counts from when the station named it.
      const song = lyricsSong();
      emitWindowEvent("lyrics", {
        uri: nowUri,
        song,
        positionMs: Math.round(song?.live ? seekPosition - radioSongAt : seekPosition),
        playing: playerState == "playing",
      });
      // and the album-art window the current track; it fetches the cover on a
      // change and just shows it (position doesn't matter for a still image).
      const nowTitle = loadedTrack
        ? loadedTrack.artist
          ? `${loadedTrack.artist} - ${loadedTrack.name}`
          : loadedTrack.name
        : "";
      emitSkinState();
      emitWindowEvent("art", {
        uri: nowUri,
        // Free Mode: the Spotify app's song, whose cover the app gives Windows
        appSong:
          controllerMode && loadedTrack && !loadedTrack.isLocal
            ? { artist: loadedTrack.artist ?? "", title: loadedTrack.name ?? "" }
            : null,
        playing: playerState == "playing",
        // for the fullscreen visualizer's song-title flash (local files too)
        title: nowTitle,
        // a local file's or a station's (the Library shows the one playing)
        path: loadedTrack?.isLocal ? (loadedTrack.path ?? null) : null,
      });
      // Taskbar extras (title, progress, thumbnail buttons); the Rust side
      // ignores this unless they're switched on in the Windows menu.
      invoke("taskbar_update", {
        title: nowTitle,
        state: playerState,
        positionMs: Math.max(0, Math.round(seekPosition || 0)),
        durationMs: loadedTrack?.durationInMs ?? 0,
      }).catch(() => {});
      if (playerState == "playing" && ++resumeTick % 10 === 0) saveResumePoint();
      if (playerState == "playing" && loadedTrack && !loadedTrack.isLocal) {
        lastPlaying = { at: Date.now(), uri: loadedTrack.uri?.asString ?? null, positionMs: Math.round(seekPosition) };
      }
      historyTick();
      osdTick();
      lastfmTick();
    }, 1000);

    const playlistWindowEventSubscription = subscribeToWindowEvent(
      "playlistWindow",
      (event) => {
        if (event.TrackLoaded) {
          let track = event.TrackLoaded;
          loadTrack(track, event.PlayNow === true);
        } else if (event.PlayRequested !== undefined) {
          play();
        } else if (event.PauseRequested !== undefined) {
          pause();
        } else if (event.StopRequested !== undefined) {
          stop();
        } else if (event.EndReached !== undefined) {
          stop();
        } else if (event.TitleRow !== undefined) {
          titleRow = event.TitleRow;
        } else if (event.StopAfterCurrentChanged !== undefined) {
          flashTicker(`STOP AFTER CURRENT: ${event.StopAfterCurrentChanged ? "ON" : "OFF"}`);
        } else if (event.LocalTrackLoaded) {
          // A local row in the playlist was played — run it locally.
          const l = event.LocalTrackLoaded;
          loadLocalFile(l.path, {
            name: l.name,
            station: l.station,
            displayName: l.name,
            durationInMs: l.durationMs,
            sampleRate: l.sampleRate ?? 0,
            kbps: l.kbps ?? 0,
          });
        } else if (event.Ready !== undefined) {
          // the playlist came up after us: repeat the resume handshake
          emitWindowEvent("playerWindow", { PlayerReady: null });
        } else if (event.CloseRequested !== undefined) {
          showPlaylist = false;
        }
      },
    );
    // Resume handshake with the playlist (Playlist.maybeCueResume): announce we
    // are listening once this subscription is live, so the cued track isn't
    // sent before we can receive it. The Ready branch above covers the other
    // start order.
    playlistWindowEventSubscription.then(() =>
      emitWindowEvent("playerWindow", { PlayerReady: null }),
    );

    const eqWindowEventSubscription = subscribeToWindowEvent(
      "eqWindow",
      (event) => {
        if (event.CloseRequested !== undefined) showEq = false;
      },
    );

    const trackPositionSubscription = subscribeToWindowEvent(
      "trackPosition",
      (event) => {
        playlistPos = { index: event.index ?? 0, length: event.length ?? 0 };
      },
    );

    // Clicking a synced lyrics line jumps there — only for the song it belongs
    // to, and only once it's playing or paused (a stopped track has nothing to
    // seek in).
    const lyricsSeekSubscription = subscribeToWindowEvent("lyricsSeek", (e) => {
      const nowUri = loadedTrack?.isLocal ? null : currentTrackUri;
      if (!e.uri || e.uri !== (nowUri ?? lyricsSong()?.key)) return;
      if (playerState != "playing" && playerState != "paused") return;
      // a radio song can't be jumped in: the line clicked is the one being
      // sung now, so its words are timed from there (a station names a song
      // late, or a radio edit is shorter)
      if (lyricsSong()?.live) {
        radioSongAt = seekPosition - e.positionMs;
        radioSongTimed = true;
        return;
      }
      seek(Math.max(0, e.positionMs));
    });

    const playerEventsSubscription = subscribeToWindowEvent(
      "player",
      (event) => {
        // every playback event carries the track uri — keep the latest for
        // the lyrics window
        const payload =
          event.Playing ||
          event.Paused ||
          event.PositionChanged ||
          event.PositionCorrection ||
          event.Seeked ||
          event.Stopped;
        if (payload?.uri) currentTrackUri = payload.uri;

        if (event.Playing) {
          const { position_ms } = event.Playing;
          playerState = "playing";
          setPosition(position_ms);
        } else if (event.Paused) {
          const { position_ms } = event.Paused;
          playerState = "paused";
          setPosition(position_ms);
        } else if (event.Stopped) {
          playerState = "stopped";
        } else if (event.Unavailable) {
          // The song failed to load. The playlist moves on to the next one
          // (state stays "playing" so it plays), or stops after a few in a
          // row; here the ticker just says what happened.
          if (!loadedTrack?.isLocal && event.Unavailable.uri === loadedTrack?.uri?.asString) {
            flashTicker("SONG FAILED TO LOAD");
            emit("mascotReact", "sad").catch(() => {});
          }
        } else if (event.PositionCorrection) {
          const { position_ms } = event.PositionCorrection;
          setPosition(position_ms);
        } else if (event.PositionChanged) {
          const { position_ms } = event.PositionChanged;
          setPosition(position_ms);
        } else if (event.Seeked) {
          const { position_ms } = event.Seeked;
          setPosition(position_ms);
        }
      },
    );

    const cleanupDropHandler = handleDrop((urls) => {
      emitWindowEvent("playerWindow", { UrlsDropped: urls });
    });
    // Music files dropped on the main window from Explorer (file_drop.rs: the
    // windows have no Tauri drop handler, so Spotify links dropped here keep
    // working): into the playlist, and the first one plays, as in Winamp.
    const offDropped = getCurrentWindow().listen("filesDropped", (e) => {
      const paths = /** @type {string[]} */ (e.payload);
      if (paths?.length) emitWindowEvent("playerWindow", { AddLocalFiles: paths });
    });

    // The dedicated media keys and headset buttons, forwarded from Rust because
    // they arrive even when the app has no focus. They reuse the same actions as
    // the in-window shortcuts below — the difference is only where the press
    // came from. Registered on the Rust side for the Premium path only; in
    // controller mode Spotify answers these keys itself.
    // The global hotkeys (global_keys.rs) come the same way, with a few more.
    const mediaKeySubscription = listen("mediaKey", (event) => {
      switch (event.payload) {
        case "playpause": playerState === "playing" ? pause() : play(); break;
        case "play": play(); break;
        case "pause": pause(); break;
        case "next": emitNextPressed(); break;
        case "previous": emitPreviousPressed(); break;
        case "stop": stop(); break;
        case "volumeup": volume = Math.min(100, volume + 5); break;
        case "volumedown": volume = Math.max(0, volume - 5); break;
        case "forward5": if (loadedTrack) seek(Math.min(loadedTrack.durationInMs, seekPosition + 5000)); break;
        case "back5": if (loadedTrack) seek(Math.max(0, seekPosition - 5000)); break;
      }
    });

    // Classic Winamp keyboard shortcuts (main window)
    const onPlayerKeyDown = (/** @type {KeyboardEvent} */ e) => {
      const t = /** @type {HTMLElement | null} */ (e.target);
      if (
        t &&
        (t.tagName === "INPUT" ||
          t.tagName === "TEXTAREA" ||
          t.isContentEditable)
      )
        return;
      // Ctrl+D: Winamp's double size, here the UI scale for every window:
      // back to 1x from any larger scale, otherwise 2x.
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "d") {
        e.preventDefault();
        invoke("set_ui_scale", { pct: REACTIVE_WINDOW_SIZE.zoom > 1 ? 100 : 200 }).catch(
          () => {},
        );
        return;
      }
      // Ctrl+J: Winamp's jump to time (the box opens in the playlist)
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "j") {
        e.preventDefault();
        if (loadedTrack) emitWindowEvent("playerWindow", { JumpToTimeRequested: null });
        return;
      }
      // Ctrl+L: Winamp's open location (the box opens in the playlist)
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "l") {
        e.preventDefault();
        emitWindowEvent("playerWindow", { OpenUrlRequested: null });
        return;
      }
      // Ctrl+C: the playing song's Spotify link (a station's own address).
      // Text selected on this page is copied as text instead.
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "c") {
        if (e.target && String(window.getSelection?.() ?? "").trim()) return;
        e.preventDefault();
        copyCurrentLink();
        return;
      }
      // Ctrl+V: Winamp's stop after current (the playlist keeps the switch)
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "v") {
        e.preventDefault();
        if (!controllerMode) emitWindowEvent("playerWindow", { StopAfterCurrentToggle: null });
        return;
      }
      // Alt+E / Alt+G: Winamp's playlist editor and equalizer switches
      if (e.altKey && !e.ctrlKey && !e.metaKey && ["e", "g"].includes(e.key.toLowerCase())) {
        e.preventDefault();
        if (e.key.toLowerCase() === "e") showPlaylist = !showPlaylist;
        else showEq = !showEq;
        return;
      }
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      const k = e.key.toLowerCase();
      const acted = () => e.preventDefault();
      switch (k) {
        case "z": acted(); emitPreviousPressed(); break;
        case "x": acted(); play(); break;
        case "c": acted(); pause(); break;
        case "v": acted(); stop(); break;
        case "b": acted(); emitNextPressed(); break;
        case " ": acted(); playerState === "playing" ? pause() : play(); break;
        case "s": acted(); shuffle = !shuffle; break;
        case "r": acted(); repeat = (repeat + 1) % 3; break;
        // J: Winamp's jump to file, opened over the playlist
        case "j": acted(); emitWindowEvent("playerWindow", { JumpRequested: null }); break;
        // Q: queue the playlist's selection to play next, from here too
        case "q": acted(); emitWindowEvent("playerWindow", { QueueRequested: null }); break;
        case "f": acted(); toggleLoveCurrent(); break;
        // F1: every key, in a little guide window
        case "f1": acted(); invoke("show_whats_new", { keysOnly: true }).catch(() => {}); break;
        case "arrowup": acted(); volume = Math.min(100, volume + 5); break;
        case "arrowdown": acted(); volume = Math.max(0, volume - 5); break;
        case "arrowright":
          acted();
          if (loadedTrack)
            seek(Math.min(loadedTrack.durationInMs, seekPosition + 5000));
          break;
        case "arrowleft":
          acted();
          if (loadedTrack) seek(Math.max(0, seekPosition - 5000));
          break;
        case "l":
          acted();
          // (in Free Mode it's just Local Media: no Spotify session there)
          invoke("set_library_window_visible", { visible: true });
          break;
        // Open local files off disk: O for a file picker, Shift+O for a whole
        // folder. A non-drag entry point for playing your own MP3s/FLACs.
        case "o":
          acted();
          e.shiftKey ? openLocalFolder() : openLocalFiles();
          break;
      }
    };
    document.addEventListener("keydown", onPlayerKeyDown);
    // The same keys pressed in the other windows (see lib/shortcuts.js).
    const forwardedKeySubscription = subscribeToWindowEvent("forwardedKey", (e) =>
      onPlayerKeyDown(
        /** @type {any} */ ({
          key: e.key,
          shiftKey: e.shift,
          ctrlKey: e.ctrl,
          metaKey: false,
          altKey: e.alt ?? false,
          target: null,
          preventDefault() {},
        }),
      ),
    );

    const audioDeviceSubscription = listen("audioDeviceChanged", () =>
      reapplyAfterDeviceChange(),
    );
    // Spotify refused the song's key (lib.rs: songRefused). No skipping on:
    // wait and ask for the same song again (refusedWaits: up to about a
    // minute for a rate limit, once for an account Spotify refuses). Still
    // refused after that: say what's going on, and offer Soloist and Free
    // Mode, which play the songs another way.
    // Soloist just came on (set up in its window, or turned on): the song
    // Spotify refused, through it now
    const soloistReadySubscription = listen("soloistReady", () => {
      if (refusedThisRun) retryThroughSoloist();
    });
    // Soloist lost its Spotify session: pair it again (once a run)
    let pairingAsked = false;
    const soloistPairingSubscription = listen("soloistNeedsPairing", async () => {
      if (pairingAsked) return;
      pairingAsked = true;
      const again = await ask("Spotify Soloist isn't signed in to your Spotify any more, so it can't play. Pair it again? (It takes a moment, in the Spotify app.)", {
        title: "Spotiamp+",
        kind: "warning",
        okLabel: "Pair again",
        cancelLabel: "Not now",
      }).catch(() => false);
      if (again) invoke("show_soloist_setup").catch(() => {});
    });
    const refusedSubscription = listen("songRefused", (e) => {
      const { uri, streak, played, code = 0 } = /** @type {{ uri: string, streak: number, played: boolean, code?: number }} */ (e.payload);
      if (loadedTrack?.uri?.asString !== uri) return;
      refusedThisRun = true;
      clearTimeout(refusedTimer);
      const wait = refusedWaits(code)[streak - 1];
      // a rate limit: hold other songs back too until this wait is over
      if (wait && code !== 1) keyBackoffUntil = performance.now() + wait;
      if (wait) {
        flashTicker(`SPOTIFY HELD THE SONG BACK, TRYING AGAIN IN ${wait / 1000} S`, wait);
        // picked up again on a rebuilt player just now: from that spot
        const fresh = lastReapply?.uri === uri && Date.now() - lastReapplyAt < 20_000;
        const again = fresh && lastReapply ? lastReapply : { uri, positionMs: 0, play: true };
        refusedTimer = setTimeout(() => {
          if (loadedTrack?.uri?.asString === uri) invoke("load_track", again).catch(() => {});
        }, wait);
        return;
      }
      flashTicker(code === 1 ? "SPOTIFY WON'T SEND THIS ACCOUNT'S SONGS HERE" : "SPOTIFY WON'T SEND SONGS RIGHT NOW", 6000);
      if (!freeModeOffered) offerFreeMode(played, code);
    });
    // the song didn't load on the player just rebuilt (lib.rs
    // note_player_rebuilt): once more, at the same spot
    const reloadSubscription = listen("reloadAfterRebuild", (e) => {
      if (!lastReapply || lastReapply.uri !== e.payload || loadedTrack?.uri?.asString !== e.payload) return;
      invoke("load_track", lastReapply).catch(() => {});
    });
    // Spotify closes the connection now and then and the app reconnects by
    // itself; the song stopped there and stayed stopped ("the music stops by
    // itself"). If one was playing when it dropped, carry on with it, at the
    // spot it had reached.
    /** the song that was playing when the connection dropped */
    let resumeAfterDrop = /** @type {string | null} */ (null);
    // Ctrl+J's jump to time: the playlist's box sends where to (never past
    // the end of the song)
    // a modern skin's buttons and sliders (routes/modern)
    const skinCommandSubscription = subscribeToWindowEvent("skinCommand", (c) => {
      if (typeof c.volume === "number") volume = Math.round(Math.min(100, Math.max(0, c.volume)));
      if (typeof c.balance === "number") balance = Math.round(Math.min(100, Math.max(-100, c.balance)));
      if (typeof c.shuffle === "boolean") shuffle = c.shuffle;
      if (typeof c.repeat === "number") repeat = c.repeat;
      if (c.play) play();
      if (c.pause) pause();
      if (c.stop) stop();
      if (c.next) emitNextPressed();
      if (c.previous) emitPreviousPressed();
    });
    const seekToSubscription = listen("seekTo", (e) => {
      const ms = Number(/** @type {any} */ (e.payload)?.positionMs);
      if (!loadedTrack || !Number.isFinite(ms)) return;
      const end = loadedTrack.durationInMs ? loadedTrack.durationInMs - 1000 : ms;
      seek(Math.max(0, Math.min(ms, end)));
    });
    const droppedSubscription = listen("spotifyDropped", () => {
      if (resumeAfterDrop || controllerMode) return; // keep the first note if reconnecting takes tries
      droppedAt = Date.now();
      resumeAfterDrop = Date.now() - lastPlaying.at < 15_000 ? lastPlaying.uri : null;
    });
    const reconnectedSubscription = listen("spotifyReconnected", () => {
      const uri = resumeAfterDrop;
      resumeAfterDrop = null;
      // still the same song, and nobody paused or changed it meanwhile; the
      // old player may have played on from its buffer until the reconnect
      // stopped it, so take the last second it was seen at
      if (!uri || loadedTrack?.uri?.asString !== uri || lastPlaying.uri !== uri || playerState === "paused") return;
      const jumped = lastSeek.uri === uri && lastSeek.at > droppedAt - 3000;
      invoke("load_track", { uri, positionMs: jumped ? lastSeek.positionMs : lastPlaying.positionMs, play: true }).catch(() => {});
    });

    return () => {
      clearTimeout(reopenTimer);
      clearTimeout(whatsNewTimer);
      clearInterval(tickerInterval);
      audioDeviceSubscription.then((unlisten) => unlisten());
      reloadSubscription.then((unlisten) => unlisten());
      refusedSubscription.then((unlisten) => unlisten());
      soloistReadySubscription.then((unlisten) => unlisten());
      soloistPairingSubscription.then((unlisten) => unlisten());
      clearTimeout(refusedTimer);
      droppedSubscription.then((unlisten) => unlisten());
      seekToSubscription.then((unlisten) => unlisten());
      reconnectedSubscription.then((unlisten) => unlisten());
      playerEventsSubscription.then((unlisten) => unlisten());
      playlistWindowEventSubscription.then((unlisten) => unlisten());
      eqWindowEventSubscription.then((unlisten) => unlisten());
      trackPositionSubscription.then((unlisten) => unlisten());
      lyricsSeekSubscription.then((unlisten) => unlisten());
      mediaKeySubscription.then((unlisten) => unlisten());
      forwardedKeySubscription.then((unlisten) => unlisten());
      skinCommandSubscription.then((unlisten) => unlisten());
      cleanupDropHandler();
      offDropped.then((f) => f()).catch(() => {});
      stopLocalPoll();
      document.removeEventListener("keydown", onPlayerKeyDown);
    };
  });

  /**
   * @param {HTMLElement} element
   */
  function makeWindowDraggable(element) {
    makeTauriWindowDraggable(element, {
      async onStart({ startPosition, windowSize }) {
        // Tell the native dock manager to freeze the player's connected group so
        // the whole stack moves in lockstep for this drag.
        await emitWindowEvent("playerWindow", { DragStarted: null });
        const playlistWindow = await Window.getByLabel("playlist");
        const [playlistPosition, playlistSize, monitor] = await Promise.all([
          playlistWindow?.outerPosition(),
          playlistWindow?.outerSize(),
          currentMonitor(),
        ]);
        const playlistRect =
          playlistPosition && playlistSize
            ? rectFromPositionAndSize(playlistPosition, playlistSize)
            : undefined;
        const startRect = rectFromPositionAndSize(startPosition, windowSize);
        const dockedAtStart = playlistRect
          ? isDocked(startRect, playlistRect)
          : false;

        return {
          docked: dockedAtStart,
          dockedAtStart,
          groupStartRect:
            dockedAtStart && playlistRect
              ? boundingRect([startRect, playlistRect])
              : startRect,
          playlistRect,
          screenBounds: monitor
            ? rectFromPositionAndSize(
                monitor.workArea.position,
                monitor.workArea.size,
              )
            : undefined,
          screenSnapped: false,
        };
      },
      mapPosition(rawPosition, context, { startPosition, windowSize }) {
        let position = rawPosition;
        if (context.playlistRect && !context.dockedAtStart) {
          const rawRect = {
            ...rawPosition,
            width: windowSize.width,
            height: windowSize.height,
          };
          const snapDistance = context.docked
            ? STICKY_SNAP_DISTANCE
            : SNAP_DISTANCE;
          const snapped = snapPosition(
            rawRect,
            context.playlistRect,
            snapDistance,
          );
          position = snapped?.position ?? rawPosition;
          context.docked = snapped !== undefined;
        }

        if (context.screenBounds) {
          const movingGroupRect = {
            x: context.groupStartRect.x + position.x - startPosition.x,
            y: context.groupStartRect.y + position.y - startPosition.y,
            width: context.groupStartRect.width,
            height: context.groupStartRect.height,
          };
          const snappedGroupPosition = snapRectIntoBounds(
            movingGroupRect,
            context.screenBounds,
            context.screenSnapped ? STICKY_SNAP_DISTANCE : SNAP_DISTANCE,
          );

          if (snappedGroupPosition) {
            position = {
              x: position.x + snappedGroupPosition.x - movingGroupRect.x,
              y: position.y + snappedGroupPosition.y - movingGroupRect.y,
            };
          }
          context.screenSnapped = snappedGroupPosition !== undefined;
        }

        return position;
      },
      async onEnd() {
        await emitWindowEvent("playerWindow", { DragEnded: null });
      },
    });
  }
</script>

<main class:shade={shadeActive} class:inactive={!windowActive} onwheel={onWheelVolume} oncontextmenu={openMainMenu}>
  <div class="sprite main-sprite"></div>

  <!-- 🦙 easter egg: click the Winamp titlebar logo -->
  <button
    class="llama-trigger"
    data-no-drag
    onclick={openAbout}
    aria-label="About"
  ></button>
  {#if showLlama}
    <div class="llama-about" data-no-drag role="dialog" aria-label="About Spotiamp+">
      <!-- click anywhere that isn't a link to close -->
      <button class="llama-close-layer" aria-label="Close" onclick={() => (showLlama = false)}
      ></button>
      <div class="llama-content">
        <div class="llama-art">🦙</div>
        <div class="llama-phrase">IT REALLY WHIPS THE LLAMA'S ASS!</div>
        <div class="llama-version">
          Spotiamp+{appVersion ? ` v${appVersion}` : ""} · Spotify's music, Winamp's soul
        </div>
        <div class="llama-credits">
          Built on Spotiamp by Ted Steen · extended by fdeox<br />
          Tauri · Rust · Svelte · librespot
        </div>
        <div class="llama-links">
          <button onclick={() => openLink("github")}>GitHub</button>
          <button onclick={() => openLink("discord")}>Discord</button>
          <button onclick={() => openLink("license")}>License</button>
        </div>
        <div class="llama-hint">(click to close)</div>
      </div>
    </div>
  {/if}

  <div class="sprite stereo-mono-sprite stereo-mono-sprite-mono"></div>
  <div
    class="sprite stereo-mono-sprite stereo-mono-sprite-stereo"
    class:stereo-mono-sprite-enabled={playerState != "stopped" &&
      playerState != "unavailable"}
  ></div>

  <!-- kbps / kHz readouts (Spotify streams 320 kbps at 44.1 kHz; a local file
       its own), in the skin's TEXT.BMP letters inside MAIN.BMP's two boxes,
       where Winamp puts them -->
  {#if playerState != "stopped" && playerState != "unavailable"}
    <TextTicker unavailable={false} text={lcdKbps(loadedTrack?.isLocal ? loadedTrack.kbps : 320)} textOverride={undefined} x={111} y={43} chars={3} />
    <TextTicker unavailable={false} text={lcdKhz(loadedTrack?.isLocal ? loadedTrack.sampleRate : 44100)} textOverride={undefined} x={156} y={43} chars={2} />
  {/if}

  <button
    class="sprite eq-btn"
    class:eq-btn-enabled={showEq}
    onclick={() => {
      // The EQ needs our own audio pipeline, which controller mode doesn't have.
      if (!controllerMode) showEq = !showEq;
    }}
    aria-label="Toggle equalizer"
  ></button>
  <button
    class="sprite playlist-btn"
    class:playlist-btn-enabled={showPlaylist}
    onclick={() => (showPlaylist = !showPlaylist)}
    aria-label="Toggle playlist"
  ></button>
  <button
    class="sprite shuffle-btn"
    class:active={shuffle}
    onclick={() => (shuffle = !shuffle)}
    aria-label="Shuffle"
  ></button>
  <button
    class="sprite repeat-btn"
    class:active={repeat > 0}
    class:repeat-one={repeat === 2}
    onclick={() => (repeat = (repeat + 1) % 3)}
    aria-label="Repeat"
  ></button>
  <div class="sprite playpause-sprite playpause-{playerState}"></div>

  <div
    use:makeWindowDraggable
    class="sprite titlebar-sprite"
    id="titlebar"
  ></div>

  <button
    class="sprite close-btn"
    onclick={() => emitWindowEvent("playerWindow", { CloseRequested: null })}
    aria-label="Close"
  ></button>
  <button
    class="sprite minimize-btn"
    onclick={() => getCurrentWindow().minimize()}
    aria-label="Minimize"
  ></button>
  <button
    class="sprite shade-btn"
    onclick={() => (shadeActive = true)}
    aria-label="Windowshade mode"
  ></button>

  <div class="sprite side-buttons"></div>

  {#if fontTitle}
    <WinampTitle unavailable={playerState == "unavailable"} text={trackDisplayText} textOverride={tickerOverrideText} />
  {:else}
    <TextTicker
      unavailable={playerState == "unavailable"}
      text={trackDisplayText}
      textOverride={tickerOverrideText}
      x={111}
      y={27}
    />
  {/if}
  <div class:hidden={timeDisplayHidden}>
    <NumberDisplay number={currentTime.m} x={48} y={26} />
    <NumberDisplay number={currentTime.s} x={78} y={26} />
  </div>
  <!-- click the time to toggle elapsed / remaining (classic Winamp) -->
  <button
    class="time-toggle"
    onclick={() => (showRemaining = !showRemaining)}
    aria-label="Toggle elapsed or remaining time"
    title="Elapsed / remaining"
  ></button>
  <!-- the spectrum / oscilloscope in the skin's colours; double-click opens
       the visualizer window -->
  <MainVis
    {visualizer}
    waveCommand={controllerMode ? "loopback_waveform" : "take_latest_waveform"}
    onOpen={() => invoke("set_visualizer_window_visible", { visible: true })}
  />
  <input
    type="range"
    class="sprite volume-sprite"
    style:--volume={volume}
    style:--volume-row={volumeSpriteRow}
    id="volume"
    min="0"
    max="100"
    bind:value={volume}
    onmousedown={() => (uiInputState = "volume-change")}
    onmouseup={() => (uiInputState = "nothing")}
  />
  <input
    type="range"
    class="sprite balance-sprite"
    style:--balance-row={balanceRow}
    id="balance"
    min="-100"
    max="100"
    bind:value={balance}
    onmousedown={() => (uiInputState = "balance-change")}
    onmouseup={() => (uiInputState = "nothing")}
    ondblclick={() => (balance = 0)}
  />
  <input
    type="range"
    class="sprite seek-position-sprite"
    class:hidden={stoppedOrUnavailable}
    id="seek-position"
    min="0"
    max={loadedTrack?.durationInMs}
    step="1000"
    bind:value={sliderSeekPosition}
    onmousedown={() => (uiInputState = "seeking")}
    onmouseup={() => {
      seek(sliderSeekPosition);
      uiInputState = "nothing";
    }}
  />

  {#each controlButtons as button}
    <button
      class="sprite control-buttons-sprite"
      style:--button-x={`calc(16px + (var(--button-width) * ${button.index}))`}
      style:--button-y="88px"
      style:--button-idx={button.index}
      style:width={button.width}
      onclick={button.click}
      aria-label={button.label}
    ></button>
  {/each}

  <!-- Eject, as on Winamp: open files (Shift: a folder), as the O key -->
  <button
    class="sprite eject-btn"
    onclick={(e) => (e.shiftKey ? openLocalFolder() : openLocalFiles())}
    aria-label="Open files"
    title="Open files (O)"
  ></button>

  <!--
    Classic Winamp windowshade: the player collapses to a single 275x14 bar.
    Kept self-contained so the normal layout above stays untouched — `main.shade`
    hides every other child (see the CSS below).
  -->
  {#if shadeActive}
    <div class="shade-overlay">
      <div class="sprite shade-bar" use:makeWindowDraggable></div>
      <!--
        Classic shade layout (verified against the skin sprite's own recesses
        and Webamp's reference CSS): the title sits in the recess at x=79, and
        the time is the small TEXT.BMP "mini time" at x=127 — not the big
        NUMBERS.BMP digits the expanded window uses.
      -->
      <TextTicker
        unavailable={playerState == "unavailable"}
        text={trackDisplayText}
        textOverride={tickerOverrideText}
        x={79}
        y={4}
        chars={9}
      />
      <MiniTime minutes={currentTime.m} seconds={currentTime.s} x={127} y={4} layout="shade" clear={timeDisplayHidden} />
      <!--
        The shade bar sprite has the transport icons drawn into it, spaced ~10px
        apart from x=166 (measured off the skin's own bitmap). These are just the
        hit areas over them, reusing the expanded window's handlers.

        They fire on pointerdown rather than click: the drag handle calls
        preventDefault() on pointerdown, which suppresses the synthesized click
        that would normally follow, so an onclick here would never run.
      -->
      {#each controlButtons as button, i}
        <button
          class="shade-ctrl"
          data-no-drag
          style:--cx={166 + i * 10}
          onpointerdown={(e) => {
            e.stopPropagation();
            button.click();
          }}
          aria-label={button.label}
        ></button>
      {/each}
      <!-- seek bar: track sprite (0,36) 17x7 with the 3x7 thumb (20,36) -->
      {#if !stoppedOrUnavailable}
        <button
          class="sprite shade-position"
          data-no-drag
          onpointerdown={shadeSeek}
          aria-label="Seek"
        ></button>
        <div
          class="sprite shade-thumb"
          style:--sprite-x="{226 + shadeProgress * 14}px"
        ></div>
      {/if}
      <button
        class="sprite unshade-btn"
        onclick={() => (shadeActive = false)}
        aria-label="Leave windowshade mode"
      ></button>
      <button
        class="sprite minimize-btn"
        onclick={() => getCurrentWindow().minimize()}
        aria-label="Minimize"
      ></button>
      <button
        class="sprite close-btn"
        onclick={() => emitWindowEvent("playerWindow", { CloseRequested: null })}
        aria-label="Close"
      ></button>
    </div>
  {/if}
</main>

<style>
  /* Winamp's cursor over the song title, if the skin has one */
  main :global(.text-container) {
    cursor: var(--skin-cur-songname, var(--skin-cur-normal, url(/src/static/assets/skins/base-2.91/MAINMENU.CUR))), auto;
  }
  button.close-btn {
    cursor: var(--skin-cur-close, url(/src/static/assets/skins/base-2.91/CLOSE.CUR)), default;
    --sprite-url: var(--skin-titlebar);
    --sprite-x: 264px;
    --sprite-y: 3px;
    width: 9px;
    height: 9px;
    background-position: -18px 0px;
  }

  button.close-btn:active {
    background-position-y: -9px;
  }

  button.minimize-btn {
    cursor: var(--skin-cur-min, url(/src/static/assets/skins/base-2.91/MAINMENU.CUR)), auto;
    --sprite-url: var(--skin-titlebar);
    --sprite-x: 244px;
    --sprite-y: 3px;
    width: 9px;
    height: 9px;
    background-position: -9px 0px;
  }

  button.minimize-btn:active {
    background-position-y: -9px;
  }

  /* ---- windowshade mode ------------------------------------------------
     TITLEBAR.BMP (344x87) classic layout:
       shade bar   (27,29) 275x14   ·  shade button   (0,18) 9x9
       pressed     (9,18)           ·  unshade button (0,27) 9x9
     The overlay is the only visible child while shaded.                  */
  main.shade > :not(.shade-overlay) {
    display: none;
  }
  .shade-overlay {
    position: absolute;
    inset: 0;
  }
  .shade-bar {
    --sprite-url: var(--skin-titlebar);
    --sprite-x: 0px;
    --sprite-y: 0px;
    width: 275px;
    height: 14px;
    background-position: -27px -29px;
  }
  button.shade-btn,
  button.unshade-btn {
    --sprite-url: var(--skin-titlebar);
    --sprite-x: 254px;
    --sprite-y: 3px;
    width: 9px;
    height: 9px;
  }
  button.shade-btn {
    background-position: 0px -18px;
  }
  button.shade-btn:active {
    background-position: -9px -18px;
  }
  button.unshade-btn {
    background-position: 0px -27px;
  }
  button.unshade-btn:active {
    background-position: -9px -27px;
  }
  /* windowshade seek bar — sprites verified against Webamp's skin sprite map */
  button.shade-position {
    --sprite-url: var(--skin-titlebar);
    --sprite-x: 226px;
    --sprite-y: 4px;
    width: 17px;
    height: 7px;
    background-position: 0px -36px;
    border: none;
    padding: 0;
    cursor: pointer;
    z-index: 5;
  }
  .shade-thumb {
    --sprite-url: var(--skin-titlebar);
    --sprite-y: 4px;
    width: 3px;
    height: 7px;
    background-position: -20px -36px;
    pointer-events: none;
    z-index: 6;
  }
  /* transparent hit areas over the transport icons drawn into the shade bar */
  button.shade-ctrl {
    position: absolute;
    z-index: 5;
    left: calc(var(--cx) * 1px * var(--zoom));
    top: 0;
    width: calc(10px * var(--zoom));
    height: calc(14px * var(--zoom));
    border: none;
    background: transparent;
    padding: 0;
    cursor: pointer;
  }

  .side-buttons {
    --sprite-url: var(--skin-titlebar);
    --sprite-x: 10px;
    --sprite-y: 22px;
    width: 8px;
    height: 43px;
    background-position: -304px 0px;
  }

  /* transparent hit-area over the time readout to toggle elapsed/remaining */
  button.time-toggle {
    position: absolute;
    left: calc(39px * var(--zoom));
    top: calc(25px * var(--zoom));
    width: calc(63px * var(--zoom));
    height: calc(15px * var(--zoom));
    background: transparent;
    border: none;
    padding: 0;
    cursor: pointer;
    z-index: 3;
  }
  button.playlist-btn {
    --sprite-url: var(--skin-shufrep);
    --sprite-x: 242px;
    --sprite-y: 58px;
    width: 23px;
    height: 12px;
    background-position: -23px -61px;
  }
  button.playlist-btn:active {
    background-position-x: -69px;
  }

  button.playlist-btn-enabled {
    background-position-y: -73px;
  }

  /* EQ button — sits directly left of the PL button (SHUFREP.BMP col 0) */
  button.eq-btn {
    --sprite-url: var(--skin-shufrep);
    --sprite-x: 219px;
    --sprite-y: 58px;
    width: 23px;
    height: 12px;
    background-position: 0px -61px;
  }
  button.eq-btn:active {
    background-position-x: -46px;
  }
  button.eq-btn-enabled {
    background-position-y: -73px;
  }

  /* 🦙 easter egg — invisible hit area over the titlebar Winamp logo */
  .llama-trigger {
    position: absolute;
    left: calc(6px * var(--zoom));
    top: calc(3px * var(--zoom));
    width: calc(9px * var(--zoom));
    height: calc(9px * var(--zoom));
    background: transparent;
    border: none;
    padding: 0;
    cursor: pointer;
    z-index: 50;
  }
  .llama-about {
    position: absolute;
    inset: 0;
    z-index: 60;
    background: rgba(2, 8, 2, 0.92);
    color: #00ff41;
    font-family: "px sans nouveaux", monospace;
    -webkit-font-smoothing: none;
    transform-origin: top left;
    transform: scale(var(--zoom));
    width: 275px;
    height: 116px;
  }
  /* full-bleed click target behind the text, so clicking the box closes it */
  .llama-close-layer {
    position: absolute;
    inset: 0;
    z-index: 1;
    border: none;
    background: transparent;
    cursor: pointer;
  }
  .llama-content {
    position: absolute;
    inset: 0;
    z-index: 2;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: calc(2px * var(--zoom));
    /* let clicks fall through to the close layer — except on the links */
    pointer-events: none;
  }
  .llama-art {
    font-size: 24px;
    line-height: 1;
    animation: llama-bob 0.9s ease-in-out infinite alternate;
  }
  .llama-version {
    font-size: calc(8px * var(--px-crisp, 1));
    color: #6fdc8c;
    text-align: center;
  }
  .llama-links {
    display: flex;
    gap: 8px;
    pointer-events: auto;
  }
  .llama-links button {
    border: none;
    background: transparent;
    padding: 0;
    font: inherit;
    font-size: calc(8px * var(--px-crisp, 1));
    color: #00ff41;
    text-decoration: underline;
    cursor: pointer;
  }
  .llama-links button:hover {
    color: #baffd0;
  }
  @keyframes llama-bob {
    from {
      transform: translateY(0) rotate(-4deg);
    }
    to {
      transform: translateY(-3px) rotate(4deg);
    }
  }
  .llama-phrase {
    font-size: 9px;
    letter-spacing: 1px;
    text-shadow: 0 0 5px rgba(0, 255, 65, 0.6);
  }
  .llama-credits {
    font-size: calc(8px * var(--px-crisp, 1));
    color: #3f9a55;
    text-align: center;
    line-height: 1.6;
  }
  .llama-hint {
    font-size: 6px;
    color: #2a6a3a;
  }

  /* SHUFREP.BMP: shuffle (47x15) + repeat (28x15), 4 states each
     (off / off-pressed / on / on-pressed stacked every 15px) */
  button.shuffle-btn {
    --sprite-url: var(--skin-shufrep);
    --sprite-x: 164px;
    --sprite-y: 89px;
    width: 47px;
    height: 15px;
    background-position: -28px 0px;
  }
  button.shuffle-btn:active {
    background-position: -28px -15px;
  }
  button.shuffle-btn.active {
    background-position: -28px -30px;
  }
  button.shuffle-btn.active:active {
    background-position: -28px -45px;
  }

  button.repeat-btn {
    --sprite-url: var(--skin-shufrep);
    /* at x 210 as in Winamp (over shuffle's last column): at 211 the main
       picture's own repeat art showed a pixel left of it */
    --sprite-x: 210px;
    --sprite-y: 89px;
    width: 28px;
    height: 15px;
    background-position: 0px 0px;
  }
  button.repeat-btn:active {
    background-position: 0px -15px;
  }
  button.repeat-btn.active {
    background-position: 0px -30px;
  }
  button.repeat-btn.active:active {
    background-position: 0px -45px;
  }
  /* the base skin has no "repeat one" art, so mark that mode with a small 1 */
  button.repeat-btn.repeat-one::after {
    content: "1";
    position: absolute;
    right: 2px;
    top: 2px;
    font-family: monospace;
    font-size: 7px;
    font-weight: bold;
    line-height: 1;
    color: #00e000;
    text-shadow: 0 0 1px #000;
  }

  /* CBUTTONS.BMP's eject (114,0 22x16; pressed below it), at 136,89 */
  button.eject-btn {
    --sprite-url: var(--skin-cbuttons);
    --sprite-x: 136px;
    --sprite-y: 89px;
    width: 22px;
    height: 16px;
    border: 0;
    padding: 0;
    background-position: -114px 0px;
  }
  button.eject-btn:active {
    background-position: -114px -16px;
  }

  .stereo-mono-sprite {
    --sprite-url: var(--skin-monoster);
    --sprite-y: 41px;
    height: 12px;
  }

  .stereo-mono-sprite-mono {
    --sprite-x: 212px;
    width: 27px;
    background-position: -29px -12px;
  }

  .stereo-mono-sprite-stereo {
    --sprite-x: 239px;
    width: 29px;
    background-position: 0px -12px;
  }

  .stereo-mono-sprite-enabled {
    background-position-y: 0px;
  }

  /* ------ SEEK POSITION ------ */
  /* Winamp's parts of POSBAR.BMP: the bar 248x10 at 0, the handle 29x10 at
     248 (pressed at 278). Never repeated: a skin's smaller POSBAR.BMP (some
     are 7 px high) used to show its first rows again below (issue #20). */
  .seek-position-sprite {
    --sprite-url: var(--skin-posbar);
    --sprite-x: 16px;
    --sprite-y: 72px;
    width: 248px;
    height: 10px;
    background-position: 0px 0px;
    background-repeat: no-repeat;
  }

  #seek-position {
    appearance: none;
    cursor: var(--skin-cur-posbar, url(/src/static/assets/skins/base-2.91/POSBAR.CUR)), default;
  }

  /* (11 px high and centred: its picture starts on the bar's top row) */
  #seek-position::-webkit-slider-thumb {
    background: var(--skin-posbar) no-repeat;
    appearance: none;
    width: 29px;
    height: 11px;
    margin-bottom: 1px;
    background-position: -248px 1px;
  }

  #seek-position::-webkit-slider-thumb:active {
    background-position: -278px 1px;
  }

  /* ------ /SEEK POSITION ------ */

  /* ------ VISUALIZER ------ */
  /* ------ /VISUALIZER ------ */

  /* ------ TITLEBAR ------ */
  .titlebar-sprite {
    --sprite-url: var(--skin-titlebar);
    width: 275px;
    height: 14px;
    background-position: -27px 0px;
    cursor: var(--skin-cur-titlebar, url(/src/static/assets/skins/base-2.91/TITLEBAR.CUR)), default;
  }
  /* another window in front: the bitmap's dim rows, as Winamp's */
  main.inactive .titlebar-sprite {
    background-position: -27px -15px;
  }
  main.inactive .shade-bar {
    background-position: -27px -42px;
  }
  /* the titlebar's buttons are the row's own; Winamp draws one over it only
     while it's pressed */
  button.close-btn:not(:active),
  button.minimize-btn:not(:active),
  button.shade-btn:not(:active),
  button.unshade-btn:not(:active) {
    background: transparent;
  }

  /* ------ /TITLEBAR ------ */

  /* ------ MAIN ------ */
  .main-sprite {
    --sprite-url: var(--skin-main);
    width: 275px;
    height: 116px;
    background-position: 0px 0px;
  }

  /* ------ /MAIN ------ */

  /* ------ PLAYPAUSE ------ */
  .playpause-sprite {
    --sprite-url: var(--skin-playpaus);
    width: 9px;
    height: 9px;
    --sprite-x: 26px;
    --sprite-y: 28px;
  }
  .playpause-playing,
  .playpause-unavailable {
    background-position: -0px 0px;
  }
  .playpause-paused {
    background-position: -9px 0px;
  }

  .playpause-stopped,
  .playpause-loaded {
    background-position: -18px 0px;
  }

  /* ------ /PLAYPAUSE ------ */

  /* ------ VOLUME ------ */
  .volume-sprite {
    --sprite-url: var(--skin-volume);
    --sprite-x: 107px;
    --sprite-y: 57px;
    width: 65px;
    /* 13 of each 15 px frame, as Winamp draws it: the 14th row is the
       sheet's separator, a magenta line under the bar on many skins */
    height: 13px;
    background-position: 0px 0px;
  }

  #volume {
    appearance: none;
    cursor: var(--skin-cur-volbal, url(/src/static/assets/skins/base-2.91/VOLBAL.CUR)), default;
    background-position-y: calc(var(--volume-row) * -15px);
  }

  #volume::-webkit-slider-thumb {
    background: var(--skin-volume) no-repeat;
    appearance: none;
    width: 14px;
    height: 11px;
    margin-bottom: 1px;
    /* at the sheet's own spot (15,422), as Winamp takes it: a sheet too
       short to have it shows no thumb, not a piece of its last frame */
    background-position: -15px -422px;
  }

  #volume::-webkit-slider-thumb:active {
    background-position: 0px -422px;
  }

  /* ------ /VOLUME ------ */

  /* ------ BALANCE ------ */
  .balance-sprite {
    --sprite-url: var(--skin-balance);
    --sprite-x: 177px;
    --sprite-y: 57px;
    width: 38px;
    height: 13px;
    /* the trough is x=9..46 in the 68px-wide BMP, as Winamp draws it; from
       x=10 the last column was x=47, past it: the sheet's filler colour, a
       blue line right of the slider on most skins */
    background-position: -9px 0px;
  }

  #balance {
    appearance: none;
    cursor: var(--skin-cur-volbal, url(/src/static/assets/skins/base-2.91/VOLBAL.CUR)), default;
    background-position-y: calc(var(--balance-row) * -15px);
  }

  #balance::-webkit-slider-thumb {
    background: var(--skin-balance) no-repeat;
    appearance: none;
    width: 14px;
    height: 11px;
    margin-bottom: 1px;
    background-position: -15px -422px;
  }

  #balance::-webkit-slider-thumb:active {
    background-position: 0px -422px;
  }

  /* ------ /BALANCE ------ */

  /* ------ CBUTTONS ------ */
  .control-buttons-sprite {
    --sprite-url: var(--skin-cbuttons);
    --button-width: 23px;
    --button-height: 18px;
    --button-state: 0;
    width: var(--button-width);
    height: var(--button-height);
    background-position: 0px 0px;
    left: calc(var(--button-x) * var(--zoom));
    top: calc(var(--button-y) * var(--zoom));
  }

  button.control-buttons-sprite {
    border: 0px;
    background-position: calc(var(--button-idx) * var(--button-width) * -1) 0px;
  }

  button.control-buttons-sprite:active {
    background-position: calc(var(--button-idx) * var(--button-width) * -1)
      calc(var(--button-height));
  }

  /* ------ /CBUTTONS ------ */
</style>
