<script>
  import { invoke } from "@tauri-apps/api/core";
  import { getVersion } from "@tauri-apps/api/app";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { onMount } from "svelte";
  import { REACTIVE_WINDOW_SIZE } from "$lib/common.svelte.js";
  import GenFrame from "../../GenFrame.svelte";

  // Set before the first paint so the window opens at this size.
  REACTIVE_WINDOW_SIZE.setSize(320, 380);

  // What each version added, in plain words, newest at the top. Only what the
  // version really has; a version without an entry just shows the keys.
  /** @type {Record<string, string[]>} */
  const NOTES = {
    "0.7.15": [
      "<b>Spotify Soloist plays the whole playlist</b> ▶️ With Spotify's autoplay off, Soloist just paused at the end of a song and the playlist stopped there. Now Spotiamp+ sees the song run out and goes on to the next one. Thanks dori!",
      "<b>Skins with small pictures look right</b> 🎨 Some skins draw the position bar, volume or balance smaller than Winamp's, and their first rows came back as glitchy lines (Tekken Emotionless Passion, Mono-Mugen, shortskirtlongjacket...). Now nothing repeats, as in Winamp. Thanks fallenjandro!",
      "<b>No more black lines in the playlist at 125 %</b>: on screens set to 125 % (or any scale but 100 %), many skins showed a thin black line under every song name.",
      "<b>Safer</b> 🔒 Spotiamp+ runs on a newer Tauri, and the parts that go online and unpack skins are updated. A skin file can no longer unpack into gigabytes, Spotiamp+'s windows run only its own scripts, and an update installs only if its signature names the version it says it is.",
    ],
    "0.7.14": [
      "<b>Portable mode</b> 🎒 Right-click > <i>Windows</i> > <i>Portable mode</i> keeps the settings, history, skins and your Spotify sign-in in a <i>data</i> folder next to the app instead of AppData, so the whole folder can go on a USB stick. There's a ready portable zip on the Releases page too: unzip it anywhere and it starts portable.",
      "<b>Ctrl+C copies the Spotify link</b> 🔗 of the song playing, from any window, or in the playlist of the songs you selected, one link a line. On a radio station it copies the station's address. Text you selected (a lyric line) is still copied as text.",
      "<b>Ctrl+Q in Jump to file</b> ⏭️ puts the highlighted song in the queue to play next, without stopping the one playing, and the box stays open for more. Its place in the queue shows next to it, [1], [2]... Ctrl+Q again takes it back out.",
      "<b>Covers for your own songs</b> 🖼️ in the album art window: the picture inside the file (MP3, FLAC, M4A...), or a cover.jpg or folder.jpg next to it. Until now only Spotify songs had one. Thanks Snap Back in Time!",
      "<b>Free Mode follows the apps you pick</b> 🎯 Right-click > <i>Follow apps</i> lists the apps playing something on your PC. Untick one (a browser playing videos, say) and Free Mode leaves it alone: its songs and covers stay out, and a video starting there no longer stops the song you're playing in Spotiamp+. The visualizer listens to the app it follows instead of everything the PC plays, and to Spotiamp+ itself while your own files play.",
      "<b>The Library in a narrow window</b> 📚 keeps its list in sight: the tree on the left gives way first, instead of the whole right side vanishing until the divider was dragged back. The columns squeeze in too, so you see the titles and lengths without scrolling sideways, and widen again with the window.",
      "<b>Cherry, Amber and Emerald</b> 🎨 dress the Library, lyrics, album art and visualizer in their own colours again, instead of the classic skin's blue grey frame.",
      "<b>Your own songs play even when the output you picked is switched off</b> 🎧 (a wireless headset, say): they go to the PC's default output instead of not playing at all.",
      "<b>When Spotify holds songs back</b>, Spotiamp+ now reads why. If it's Spotify's limit after many requests, it keeps asking for the same song for up to a minute, which is about how long that lasts, instead of giving up after 18 seconds. If it's the account, which waiting doesn't fix, it offers Spotify Soloist and Free Mode right away.",
      "<b>The song cache stops at 1 GB</b> 💾 The Spotify songs Spotiamp+ keeps for replays had no limit and could fill several GB over the months. Now the oldest ones make room, and the cache has its own <i>audio-cache</i> folder.",
    ],
    "0.7.13": [
      "<b>Modern skins' windows dock</b> 🧲 as in Winamp 5: they snap to each other and to the edges of the screen, and dragging the main window takes everything docked to it along, Spotiamp+'s own windows (the Library, lyrics, album art...) too. Hold Alt to move them all, Shift to move one alone. A window that changes size (its shade, say) brings the ones docked under it along, and its edges snap when you size it.",
      "<b>Sharp text on screens set to 125 %</b> ✨ A modern skin's text, the playlist's rows and the Library are written at the screen's own pixels, as Windows writes them, instead of written small and blown up. The skin's pictures there come out even too: no more letters and logos with some pixels twice as wide as the rest.",
      "<b>Classic skins without Winamp's window frame</b> (most of the old .wsz ones): Spotiamp+'s windows now wear a frame made from the skin's own playlist, its title in a colour that reads, and the Library takes the skin's colours, instead of Winamp's plain blue frame.",
      "<b>MMD3's drawers open again</b>: the equalizer, visualizer and the rest slide out to the right as they should.",
      "<b>A new version shows in modern skins too</b>: its button sits by the skin's main window, as it does on the classic playlist.",
    ],
    "0.7.12": [
      "<b>Modern skins' windows can be dragged</b> 🖱️ by their title bars and wherever the skin lets them, as in Winamp, and sized from their corners, on screens set to 125 % too.",
    ],
    "0.7.11": [
      "<b>The Skin Museum's Modern tab, fixed</b> 🎨 The best-known modern skins come first: Winamp Modern, Big Bento, Bento, Victhor's Winamp Classic Modern, MMD3, CornerAmp Redux and more, each with its picture, all tried in Spotiamp+. The museum's other modern skins show their pictures again: Spotiamp+ now reads them out of the skins itself, as the museum's picture server was down. A skin without a picture says so.",
      "<b>In a modern skin, Spotiamp+'s own windows close again</b> with the close button of the skin's frame: the Library, lyrics, album art, visualizer, Listening Stats, the Skin Museum and What's New.",
      "<b>Big modern skins open wholly on the screen</b>, Bento and Big Bento too, with their close and minimize buttons in reach, on screens set to 125 % as well. A skin put on from the Skin Museum no longer hides it, and Winamp Modern's visualizer no longer opens over its player.",
      "<b>Big Bento and Bento</b> no longer write the song's title, artist and album over their labels in the song info.",
    ],
    "0.7.10": [
      "<b>Winamp 5's modern skins</b> 🎨 (.wal): Winamp Modern, Big Bento and thousands more, with their own windows, playlist, equalizer and visualizer, all driving Spotiamp+. <i>Skins</i>, <i>Load a modern skin (.wal)…</i>, or the Skin Museum's new <i>Modern</i> tab. Spotiamp+'s own windows (the Library, lyrics, visualizer, album art...) and its boxes (J, Ctrl+L) wear the skin's frame and colours, as Winamp 5 did, and Lala sits on the skin. Drawn by Webamp Modern's engine. Some skins use parts of Winamp Spotiamp+ doesn't have yet: those say so and the classic look comes back.",
      "<b>Skins look the way they did in Winamp 5.666</b>, classic and modern alike: the player, equalizer and playlist were set side by side with the real Winamp and matched pixel by pixel. Text is written the way Winamp wrote it, a modern skin's colour themes work, and the playlist is Winamp's own playlist editor in every skin.",
      "<b>The Library is Winamp 5's Media Library</b> 📚 in every skin: Local Media with Winamp's artist and album filters, track numbers, years, genres, ratings (click the stars) and play counts, its search box and buttons, its right-click menus and keys (Enter, Shift+Enter, Ctrl+A, Ctrl+F), and the song playing in the playlist's colour. The lyrics, album art, visualizer and Spotiamp+'s other windows get the skin's Winamp frame (GEN.BMP).",
      "<b>Three MilkDrop presets of our own</b> 🌀 <i>Underground Journey</i>, <i>Neon Catacombs</i> and <i>Crystal Caverns</i>: endless trips down winding underground passages that speed up with the bass, in the spirit of Ryan Geiss' Winamp visualizer Monkey. In MilkDrop's list (L), in the Spotiamp+ folder. Thanks Stasiulak256!",
      "<b>When Spotify refuses your account's songs</b> (it does to some, mostly newer ones, in every app built on librespot), Spotiamp+ now offers <b>Spotify Soloist</b>, Spotify's own player: set up once (Premium, a key from Spotify's developer site, one pairing in the Spotify app) and those songs play right in Spotiamp+. Nothing changes for anyone else.",
      "<b>WMA files play</b> 🎵 through Windows' own decoder, with their tags and length, from your music folders too. A file Spotiamp+ couldn't open before gets a second try the same way.",
      "<b>Playlist folders</b> in the Library, the way Spotify has them: click one to open it; right-click it, or drag it onto the playlist, for all its playlists one after another. Open folders stay open.",
      "<b>Free Mode shows what's coming up</b> in the Spotify app: the playlist lists its song and its queue. Turn it on in the Playlist menu, <i>Show the Spotify app's queue</i>; Spotiamp+ signs in to your Spotify once, to read the queue only. If Spotify won't share an account's queue, the playlist says so.",
      "The playlist's <b>close button</b> works, and <b>Alt+E</b> and <b>Alt+G</b> show or hide the playlist and the equalizer from any window, like Winamp. Thanks embrace!",
    ],
    "0.7.9": [
      "<b>Lyrics for your own songs and radio songs</b> 🎤 Songs from your music folders and the ones a radio station plays get their lyrics too, in time with the music, from LRCLIB, a free and open lyrics database (Spotify songs keep Spotify's own). A file needs its artist and title tags; a station needs to name its songs. A station's words run from when it names the song: tuned in halfway, or out of time? Click the line being sung and they follow from there.",
      "<b>Opus</b> plays: .opus files, and Opus radio stations, so the Library's Radio lists those too.",
      "<b>Global hotkeys</b>, Winamp's own: Ctrl+Alt with Insert, Home and End plays, pauses and stops, Page Up and Page Down go to the previous and next song, and the arrows change the volume and jump 5 seconds, from any program. Turn them on under <i>Windows</i>, <i>Global hotkeys</i>.",
      "<b>Last.fm</b>: the songs you love (♡) can be loved on Last.fm too. Right-click, <i>Last.fm</i>, <i>Love songs there too</i>.",
      "<b>When Spotify refuses songs</b> (it does to some accounts, in every app built on librespot, the engine Spotiamp+ plays with): Spotiamp+ no longer skips through your playlist, which only made it worse. It waits a few seconds and asks for the same song again, and if Spotify keeps at it, says so and offers Free Mode, which plays through the Spotify app.",
      "<b>Free Mode gets lyrics and album art</b> 🎤 The song the Spotify app plays shows its words in time (from LRCLIB; click a line to jump there) and its cover, in the Lyrics and Album art windows (right-click, <i>Windows</i>).",
      "<b>Audio quality</b>: right-click, <i>Audio</i>, <i>Quality</i>: Very high (320 kbps), High (160) or Normal (96).",
      "<b>Log out of Spotify</b>, at the bottom of the right-click menu, to sign in with another account.",
      "The <b>Cherry, Amber and Emerald</b> skins: the volume, the balance and the equalizer's sliders and graph are in the skin's own colour now, dark when low and bright when high, instead of a rainbow of colours (and the balance was a solid block).",
      "<b>One window in Alt+Tab</b>, like Winamp: only the player shows there and on the taskbar, and the playlist, EQ, Library, lyrics, Lala and the rest come along with it, instead of a dozen windows each on their own.",
      "Every window's titlebar is lit, like the player's: the Library, lyrics, visualizer and album art looked faded whenever another window had the focus.",
      "Fixed: windows cut off on the right and at the bottom when Windows' text size (Accessibility) is above 100%; a radio station's time on Discord stood still instead of counting up; the Library's Radio waited on a slow station guide server instead of asking the next one. And from now on, going back to an older version keeps what a newer one saved.",
    ],
    "0.7.8": [
      "<b>Local Media</b> in the Library 🎵 Add your music folders once (right-click <i>Local Media</i>, <i>Add a folder…</i>) and every song in them is there, with its artist, album and length, to sort, filter as you type, and play or drag into the playlist like the rest. New files show up by themselves. In <b>Free Mode</b> too: the Library opens there with Local Media (and <b>L</b> or the menu opens it).",
      "<b>Radio</b> in the Library 📻 Search thousands of stations by name or genre, see the most listened ones (everywhere, or in your country), and find the ones you've played under <i>Your stations</i>. Only stations Spotiamp+ can really play are listed.",
      "<b>Drag music files from Windows Explorer</b> onto the playlist (they're added) or the main window (they play), a whole folder too.",
      "<b>Ctrl+L</b> opens a link, like Winamp's <i>Open location</i>: paste a Spotify song, album or playlist, or an <b>internet radio station</b> (SHOUTcast, Icecast, HLS, a .pls or .m3u). A station plays through the EQ and the visualizers, with the name of the song it's on.",
      "Stations in <b>full quality</b>: AAC+ (HE-AAC) ones played muffled, at half their rate and some in mono; now they play whole, in stereo. A station that drops is connected again (up to three tries).",
      "Stations everywhere: <b>Discord</b> shows one as radio, with its name 📻; a playlist saved as <b>.m3u</b> keeps its stations (with their names), and they keep their names in the playlist after a restart.",
      "<b>Long lists are quick</b>: in a playlist of 1400 songs a click used to take a sixth of a second to show; now it's instant, and so are select all, delete and Q. The Library keeps up with any size too: tens of thousands of songs scroll and filter at once.",
      "<b>Last.fm</b>: what you play goes on your Last.fm profile. Right-click, <i>Last.fm</i>, <i>Connect your Last.fm…</i> and allow Spotiamp+ on Last.fm's page. Songs scrobble once half of them (or 4 minutes) has played, and a song on repeat counts every time, as on Spotify; without internet they wait and go later.",
      "A file without tags shows its name without the .mp3 at the end.",
      "Fixed: your settings could be lost if Spotiamp+ closed right while saving them; a jump in a song made while Spotify's connection was dropping was lost; switching radio stations quickly showed an error.",
    ],
    "0.7.7": [
      "<b>Lala's wardrobe</b> 👕 20 outfits for her, from sneakers and caps to a hoodie, a guitar and a crown, each opened by one of your listening badges. Put them on and take them off in <i>Listening stats</i>, <i>WARDROBE</i> (or right-click Lala: <i>Wardrobe…</i>); one per slot, and they stay on whatever she's up to.",
      "<b>Halloween</b> 🎃 From October 24 to November 1 Lala dresses up as a little witch: a hat with a pumpkin on it and a cape. And from December 20 to January 2, a Santa hat for the New Year. Rather not? Right-click her: <i>Dress up on special days</i>.",
      "<b>33 more MilkDrop presets by Incubo</b>, among them his takes on our own visualizer patterns (Spectrum, Synthwave, Dunes, Prism…): they read the spectrum frequency by frequency and the waveform (<i>get_fft</i> and <i>get_wave</i>, from his BeatDrop), which Spotiamp+ now gives MilkDrop, scaled the way BeatDrop has it. Two of his older ones that wouldn't load work now too. 534 presets in all.",
      "The main window's <b>visualizer</b> works like Winamp's: in the skin's own colours over its dotted backdrop. Click it for the oscilloscope or to switch it off; right-click it for the Fire and Line styles, thin bands, peaks and how fast they fall. A double-click still opens the visualizer window.",
      "<b>Skins, the full Winamp way</b>: their own mouse cursors, their window shapes (rounded or cut-out edges) and, if you like, their own font for the playlist and the Library (<i>Skins</i>, <i>Use the skin's font</i>; Arial, Winamp's own, when a skin names none). The Library, lyrics, album art and other windows wear the skin's own titlebar, with the title in its own letters, and the Library's buttons sit quietly in skins that don't draw any.",
      "<b>Sharper text</b>: the pixel font of the playlist, the Library, the lyrics and the other windows now sits on whole screen pixels, at 125% and 150% display scaling too, so it's crisp instead of blurry. The lyrics come in three sizes: right-click them.",
      "A song's full name shows when you hover over it in the playlist and the Library, and the selected song's name scrolls through when it's cut off.",
      "<b>Dragging is smooth</b>: moving a window used to save its spot to disk dozens of times a second, which made it catch. Now it's saved once you let go, and the windows docked to the player move with it in one go. Windows moved onto a screen with another scale (100% and 125%, say) keep their size. Also fixed: the update button on the playlist's titlebar slipping out of place; gaps beside the album art (it fills its window now, and stays square as you resize it); the badges still to earn being hard to read.",
    ],
    "0.7.6": [
      "<b>MilkDrop</b> comes to the visualizer: real MilkDrop presets, drawn by projectM and moving with the music. Press <b>M</b> in the visualizer (or its MILKDROP button). Nearly 500 presets come with it, chosen to run smoothly, 150 of them by <b>Incubo</b> (Se7enSlasher), among them his MilkDrop takes on Spotiamp+'s own patterns. Thank you, Incubo! MilkDrop's own textures come along too. <b>L</b> opens the preset list: search it, ♥ your favourites and change only between them. A click is the next preset, PIN keeps one, double-click goes fullscreen; right-click to choose how often presets change (or to cut on the beat) and for the folder for your own <i>.milk</i> files and textures.",
      "The <b>Library</b> opens on <i>Recently played</i>, shows when each song was added or last played (a <i>Date</i> column, where there's a date to show), puts Title before Album, and its columns can be sized by dragging the lines between them.",
      "A skin of our own: <b>Spotiamp+</b>, the classic look in the logo's orange and amber, with its own titles and media library frame. Pick it under <i>Skins</i>; Winamp Classic stays the default.",
      "The <b>volume</b> slider is gentler at the bottom: its lowest quarter was next to silent, with <i>Normalize volume</i> on above all. Your volume moves to where it sounds the same as before.",
      "The kbps and kHz readouts and the playlist's times are in the skin's own letters, where Winamp puts them, and the playlist's corner shows the selected and total time, as Winamp's does. A local file's kbps and kHz are its own now, not Spotify's 320 and 44.",
      "Local <b>.wav</b> files play: they could be picked but wouldn't open. Apple Lossless .m4a files play too.",
    ],
    "0.7.5": [
      "Meet <b>Lala</b>, a little llama who sits on your player. She dances to the beat, naps when the music stops, wakes up when you pat her, cheers for new badges and has a few surprises of her own. Now and then she has something to say (a fact about the song, your streak, a tip), when she's bored she pops over to your other windows, and she goes to sleep with the sleep timer. Drag her along the edge, double-click her for a stroll, right-click her for her size, to quiet her or to hide her (also under <i>Windows</i>, <i>Lala the llama</i>).",
      "The equalizer's <b>AUTO</b> works, like Winamp's: save a curve for a song or an artist (EQ <i>Presets</i>) and it comes back whenever they play. The EQ is also remembered between runs now.",
      "<b>Ctrl+J</b> jumps to a time in the song: type 1:23 and press Enter.",
      "The playlist's <i>List</i> button (bottom right) opens the Library and the list commands, like Winamp's.",
      "Local files play in <b>Free Mode</b> too, with the EQ, the volume and balance sliders, on Discord, and again when you press Play after Stop. Thanks for the reports, Incubo!",
      "Every window now comes forward with the player and shares its one taskbar button, docked or not, like Winamp.",
      "Listening stats has a new <b>REWIND</b> tab. It opens on December 1.",
      "Turkish and other accented letters show in the scrolling title, and searching with them works.",
      "Library buttons match every skin, and a skin no longer picks up colours left over from the one before.",
      "Fixed: a moment without internet could sign you out of Spotify and stop the music. Spotiamp+ now just waits for the connection.",
      "When Spotify drops the connection (it does now and then), the song now carries on where it was once Spotiamp+ reconnects, instead of stopping. Thanks, worstmood!",
      "Fixed: no sound after Bluetooth headphones dropped out and came back. Playback now follows Windows' sound output and carries on where it was. Thanks, kaool!",
      "Fixed: after a change of screen resolution, or with a monitor gone, Spotiamp+ could open off screen. Its windows now come back on screen, together. Thanks, kaool!",
      "Fixed: going back to a smaller scale (from 3× to 1×, say) could leave the windows above the top of the screen, out of reach. Thanks, worstmood!",
      "Fixed: docked windows came apart when dragged onto a screen with another scale.",
      "Fixed: a blue line next to the balance slider on many skins.",
    ],
    "0.7.4": [
      "<b>Listening stats</b>: time listened, top songs and artists, your streak and when you listen, for the last 7 days, 30 days, year or all time (Library, or right-click the playlist, <i>Windows</i>). <i>COPY</i> puts them on the clipboard as a picture. Kept on this computer only.",
      "<b>F</b> loves a song ♡: the playing one in the main window, the selected ones in the playlist. They're in the Library under <i>Loved songs</i>, with a ♡ next to them everywhere.",
      "<b>Ctrl+V</b>: stop after the current song, like Winamp.",
      "<b>F1</b> shows every keyboard shortcut, from any window.",
      "<b>48 badges</b> in Listening stats, from your first song to 1000 hours: night owl, marathon, 30 days in a row, Winamp's birthday and more, with how close you are to each.",
      "Right-click a song, in the playlist or the Library, for its own commands: play next, love, add to a list, copy its Spotify link, show a local file in its folder.",
      "Open and save <b>.m3u</b> playlist files (right-click the playlist, <i>Playlist</i>): local files and Spotify songs, in order.",
      "Optional on-screen display: the new song, with its cover, in the corner of the screen for a few seconds (right-click the playlist, <i>Windows</i>).",
      "Skin Museum: star (☆) the skins you like and find them again under <i>★ Favorites</i>. Thanks for the idea, kaool!",
      "Fixed: Skin Museum previews were squashed (reported by kaool).",
      "Repeat one and autoplay now work for local files too.",
      "Lighter on the CPU while music plays, and closing the stats, album art, lyrics or visualizer window gives its memory back.",
      "Fixed: opening the right-click menu right after picking something in it (like a skin) could freeze the whole app.",
      "When Spotify stops sending songs (it happens now and then, often right after the app opens), Spotiamp+ reconnects within seconds instead of skipping songs in silence for half a minute.",
    ],
    "0.7.3": [
      "<b>J</b> jumps to any track: type part of its name, pick with the arrows, <b>Enter</b> plays it.",
      "<b>Q</b> queues the selected track to play next. The number on the row is its place in the queue.",
      "Picks up where you left off: your last track is ready at the same spot when you open the app.",
      "Scale every window 1× to 3× (right-click the playlist, <i>Windows</i>), or <b>Ctrl+D</b> for 2×.",
      "<b>Skin Museum</b>: browse thousands of classic Winamp skins and put one on with a click (right-click the playlist, <i>Skins</i>).",
      "50 new visualizer patterns, 100 in all: synthwave, a moonlit sea, an ECG, a spinning record, the C64 maze and more.",
      "Fullscreen visualizer: double-click it, <b>Esc</b> to come back. It also opens instantly now.",
      "<i>Copy Now Playing card</i> (right-click the playlist): an image of the player and the song to paste into Discord.",
      "Mouse wheel over the main window changes the volume.",
      "The keyboard shortcuts work from every window now, not just the main one.",
      "The right-click menu is a proper Winamp-style menu, with each key shown next to what it does. It opens on the main window too.",
      "Click a line of synced lyrics to jump the song there.",
      "<i>Instant mix</i> (right-click menu): 20 songs like the selected one, added to the list or queued to play next.",
      "The Library has <i>Recently played</i> and <i>Most played</i>, kept on this computer by Spotiamp+.",
      "Pin playlists to the top of the Library (right-click one), and drag songs or playlists from the Library onto the playlist.",
      "<i>Normalize volume</i> evens out loudness between songs (right-click the playlist, <i>Audio</i>).",
      "Optional taskbar extras: song title, progress and ⏮ ⏯ ⏭ buttons (right-click the playlist, <i>Windows</i>).",
      "The playlist's total time now counts every track.",
      "Something wrong? The error box (and the <b>?</b> tab) can copy diagnostic info for a bug report.",
      "Long playlists fill in many times faster, in the playlist and in the Library.",
      "Fixed: in a long playlist some songs got stuck on \"Failed to load\" or \"loading…\" and wouldn't play.",
      "Fixed: lists you saved looked empty in the Library.",
      "Fixed: after an hour or so of music the windows could crash to a \"!\" page.",
    ],
  };

  const KEYS = [
    ["J", "Jump to a track"],
    ["Q", "Play the selected track next"],
    ["F", "Love a song ♡"],
    ["Z X C V B", "Previous, play, pause, stop, next"],
    ["Ctrl+V", "Stop after the current song"],
    ["Ctrl+C", "Copy the Spotify link"],
    ["Ctrl+J", "Jump to a time in the song"],
    ["← →", "Seek 5 seconds"],
    ["↑ ↓ / wheel", "Volume"],
    ["S / R", "Shuffle, repeat"],
    ["Ctrl+D", "Everything 2× bigger"],
    ["O / Shift+O", "Add music files / a folder"],
    ["Ctrl+L", "Open a Spotify link or a radio station"],
    ["L", "Open the Library"],
    ["F1", "All the keys"],
  ];

  // F1: every key, by where it works.
  const ALL_KEYS = [
    {
      title: "Playing",
      keys: [
        ["Z X C V B", "Previous, play, pause, stop, next"],
        ["Space", "Play / pause"],
        ["← →", "Seek 5 seconds"],
        ["Ctrl+J", "Jump to a time in the song"],
        ["↑ ↓ / wheel", "Volume"],
        ["Ctrl+V", "Stop after the current song"],
        ["S / R", "Shuffle, repeat"],
        ["F", "Love the song ♡ (in the playlist: the selected ones)"],
        ["Ctrl+C", "Copy the song's Spotify link (in the playlist: the selected ones)"],
      ],
    },
    {
      title: "Anywhere (Windows menu: Global hotkeys)",
      keys: [
        ["Ctrl+Alt+Ins / Home / End", "Play, pause, stop"],
        ["Ctrl+Alt+PgUp / PgDn", "Previous, next"],
        ["Ctrl+Alt+↑ ↓", "Volume"],
        ["Ctrl+Alt+← →", "Seek 5 seconds"],
      ],
    },
    {
      title: "Playlist",
      keys: [
        ["J", "Jump to a track by name"],
        ["Ctrl+Q in the jump box", "Play the highlighted track next"],
        ["Q", "Play the selected track next"],
        ["Enter", "Play the selected track"],
        ["Del", "Remove the selected tracks"],
        ["Alt+↑ ↓", "Move the selected tracks"],
        ["Ctrl+A", "Select everything"],
        ["O / Shift+O", "Add music files / a folder"],
        ["Ctrl+L", "Open a link: a Spotify song, album or playlist, or a radio station"],
      ],
    },
    {
      title: "Windows",
      keys: [
        ["L", "Open the Library (type there to find a song)"],
        ["Alt+E / Alt+G", "Show or hide the playlist / the equalizer"],
        ["Ctrl+D", "Everything 2× bigger"],
        ["Double-click", "The spectrum opens the visualizer; the visualizer goes fullscreen"],
        ["F11 / Esc", "Visualizer fullscreen on / off"],
        ["F1", "This list"],
      ],
    },
  ];

  let version = $state("");
  // a test build ("0.7.4-beta.1") shows the notes of the version it leads to
  const notes = $derived(NOTES[version] ?? NOTES[version.split("-")[0]] ?? []);
  /** Opened with F1: just the keys. */
  let keysOnly = $state(false);

  onMount(() => {
    getVersion()
      .then((v) => (version = v))
      .catch(() => {});
    invoke("whats_new_keys_only")
      .then((k) => (keysOnly = Boolean(k)))
      .catch(() => {});
    // already open when F1 (or the menu) asked for the other view
    const off = getCurrentWindow().listen("whatsNewMode", (e) => (keysOnly = Boolean(e.payload)));
    return () => {
      off.then((f) => f()).catch(() => {});
    };
  });

  const close = () => invoke("close_whats_new").catch(() => {});
  const releaseNotes = () => invoke("open_external", { target: "releases" }).catch(() => {});

  /** @param {MouseEvent} e */
  function drag(e) {
    if (e.button !== 0) return;
    if (/** @type {HTMLElement} */ (e.target).closest("[data-no-drag]")) return;
    getCurrentWindow().startDragging().catch(() => {});
  }

  /** @param {KeyboardEvent} e */
  function onKey(e) {
    if (e.key === "Escape" || e.key === "Enter") close();
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="wn" data-gen-window>
  <GenFrame title={keysOnly ? "Keyboard Shortcuts" : "What's New"} onclose={close} drag={(el) => el.addEventListener("mousedown", drag)} />

  <div class="wn-body">
    {#if keysOnly}
      {#each ALL_KEYS as group}
        <h2>{group.title}</h2>
        <table>
          <tbody>
            {#each group.keys as [key, what]}
              <tr>
                <td class="wn-key"><kbd>{key}</kbd></td>
                <td>{what}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/each}
      <p class="wn-hint">
        The keys work in every window, except that letters in the Library search.
        Everything is also in the right-click menu.
      </p>
    {:else}
    <h1>Spotiamp+ {version}</h1>
    {#if notes.length}
      <h2>New in this version</h2>
      <ul>
        {#each notes as note}
          <!-- the notes are the constants above, not user data -->
          <li>{@html note}</li>
        {/each}
      </ul>
    {/if}
    <h2>Keys worth knowing</h2>
    <table>
      <tbody>
        {#each KEYS as [key, what]}
          <tr>
            <td class="wn-key"><kbd>{key}</kbd></td>
            <td>{what}</td>
          </tr>
        {/each}
      </tbody>
    </table>
    <p class="wn-hint">
      The keys work in every window, except the Library, where typing searches.
      Everything else is in the right-click menu, with each key shown next to
      what it does. You can open this again from its <b>Help</b> menu.
    </p>
    {/if}
  </div>

  <div class="wn-footer">
    {#if !keysOnly}
      <button class="wn-btn" onclick={releaseNotes}>Release notes</button>
    {/if}
    <button class="wn-btn wn-ok" onclick={close}>OK</button>
  </div>
</div>

<style>
  @font-face {
    font-family: px sans nouveaux;
    font-style: normal;
    font-weight: 400;
    src:
      local("px sans nouveaux"),
      url(/src/static/assets/px_sans_nouveaux.woff) format("woff");
  }

  :global(html),
  :global(body) {
    margin: 0;
    overflow: hidden;
    background: #000;
  }

  .wn {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    /* The same skin-following frame as the other plugin windows. */
    --frame: var(--skin-titlebarcolor, var(--skin-genexwndbg, var(--skin-plbg, #1a1a2a)));
    /* GEN.BMP's frame (GenFrame) behind the insides, which keep to its room */
    background: #000;
    box-sizing: border-box;
    padding: 20px 8px 14px 11px;
    isolation: isolate;
    user-select: none;
  }


  .wn-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    margin: 0;
    padding: 6px 9px 8px;
    background: var(--skin-plbg, #000);
    border: 1px solid #0c0d12;
    box-shadow: inset 1px 1px 0 #0e0f16, inset -1px -1px 0 #3a3f52;
    font-family: "px sans nouveaux", sans-serif;
    font-size: calc(8px * var(--px-crisp, 1));
    -webkit-font-smoothing: none;
    line-height: 1.5;
    color: var(--skin-plnormal, #00ff41);
    user-select: text;
    scrollbar-width: thin;
    scrollbar-color: color-mix(in srgb, var(--skin-plnormal, #00ff41) 40%, transparent) transparent;
  }
  h1 {
    margin: 0 0 4px;
    font-size: calc(16px * var(--px-crisp, 1));
    font-weight: 700;
    color: var(--skin-plcurrent, #fff);
  }
  h2 {
    margin: 10px 0 3px;
    font-size: calc(8px * var(--px-crisp, 1));
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 1px;
    color: var(--skin-plcurrent, #fff);
  }
  ul {
    margin: 0;
    padding-left: 13px;
  }
  li {
    margin: 0 0 4px;
  }
  li :global(b) {
    color: var(--skin-plcurrent, #fff);
  }
  table {
    border-collapse: collapse;
    width: 100%;
  }
  td {
    padding: 2px 0;
    vertical-align: top;
  }
  .wn-key {
    width: 1%;
    white-space: nowrap;
    padding-right: 8px;
  }
  kbd {
    display: inline-block;
    padding: 0 4px;
    font-family: inherit;
    font-size: calc(8px * var(--px-crisp, 1));
    color: var(--skin-plcurrent, #fff);
    border: 1px solid color-mix(in srgb, var(--skin-plnormal, #00ff41) 55%, transparent);
    border-radius: 2px;
  }
  .wn-hint {
    margin: 10px 0 0;
    color: color-mix(in srgb, var(--skin-plnormal, #00ff41) 70%, transparent);
  }

  .wn-footer {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    padding: 5px 4px 3px;
  }
  .wn-btn {
    font-family: "px sans nouveaux", sans-serif;
    font-size: calc(8px * var(--px-crisp, 1));
    -webkit-font-smoothing: none;
    padding: 2px 10px;
    color: var(--skin-titletext, var(--skin-genexbtntext, #fff));
    background: color-mix(in srgb, var(--frame) 88%, #fff);
    border: 1px solid;
    border-color: color-mix(in srgb, var(--frame) 60%, #fff)
      color-mix(in srgb, var(--frame) 50%, #000) color-mix(in srgb, var(--frame) 50%, #000)
      color-mix(in srgb, var(--frame) 60%, #fff);
    cursor: pointer;
  }
  .wn-btn:active {
    border-color: color-mix(in srgb, var(--frame) 50%, #000)
      color-mix(in srgb, var(--frame) 60%, #fff) color-mix(in srgb, var(--frame) 60%, #fff)
      color-mix(in srgb, var(--frame) 50%, #000);
  }
  .wn-ok {
    min-width: 54px;
  }
</style>
