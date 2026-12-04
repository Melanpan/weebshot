# Changelog

## Unreleased

### New

- **Find stitchable scenes.** The Stitch tab can search a whole episode for camera pans
  (**Ctrl+Shift+S**). Each one is listed with a rough panorama, and shown in a
  new *Pans* lane on the timeline; one click marks it as In/Out and stitches it. A quick search
  takes about a minute per episode. A thorough one also stitches every pan and lists only
  those that work. **Alt+↑**/**Alt+↓** jump between scenes, showing each one's whole
  panorama in the player; double-click it to stitch. In the Stitch tab, Page Up/Down and
  Home/End step through the list.
- **MCP: `stitch_find_scenes`** runs the same search for an agent. `jobs_get` lists the scenes as
  they are found, and its preview shows their panoramas on one contact sheet.

### Fixes

- **Subtitle lines that start before the visible part of the timeline covered the lane label**,
  and their text was cut off. They now stop at the edge of the track, with the text starting
  there.

## 0.6.2 — 2026-12-03

This release fixes the background removal preview after opening another file.

### Fixes

- **Opening a new file with the background removal preview open showed the old result over
  it.** The preview ran before the new file's first frame was up, so it cut out the previous
  picture. It now waits for the new frame, and likewise after a seek.

## 0.6.1 — 2026-12-03

This release fixes two background removal problems.

### Fixes

- **Transparent WebM cutouts showed the original background in some players.** VP9 stores
  transparency as a separate layer that Safari, QuickTime and other players ignore, and the
  colour layer still held the full frame. The colour under transparent pixels is now black, so
  those players show the subject on black. Files are also a little smaller.
- **Background removal no longer fails when the GPU drops out partway through a clip** ("Device
  is lost" on Windows). On *Auto* it finishes the remaining frames on the CPU and says so in the
  log.

## 0.6.0 — 2026-12-02

This release adds optional background removal, opens images, and exports frame ranges as PNG
files. It also fixes stitching of curving pans and two Windows export problems.

### New features

- **Background removal (optional).** The new **AI** tab cuts the subject out of a frame with
  BEN3. Nothing is included or downloaded until you install the model in *Options → AI models*
  (about 415 MB). It then runs offline, on the GPU when one is usable (Vulkan, Direct3D 12 or
  Metal through WebGPU) and on the CPU otherwise.
  - Works on the current frame, an In→Out range (WebM with transparency, APNG, GIF or a folder
    of PNG frames), a stitch result, or an image.
  - Transparent or solid-colour background; optionally also saves the mask.
  - **Preview** (Ctrl+B) shows the result on the paused frame, in the tab and over the video, so
    you can check it before saving.
  - **PSD** (Alt+B) saves the untouched frame with the mask as its layer mask, to clean up the
    edges by hand.
  - Each model keeps its own settings. The weights come under the
    [DINOv3 License](https://github.com/facebookresearch/dinov3/blob/main/LICENSE.md).
  - [How to use it](https://github.com/Melanpan/weebshot/blob/v0.6.0/docs/ai.md).
- **Open images.** PNG, JPEG, WebP, AVIF, BMP and TIFF open like a video, without a timeline:
  save them in another format, crop, upscale with Anime4K, or remove the background. Paste a
  picture with Ctrl+V (or *File → Paste picture or file*); a copied file opens the same way.
- **PNG frames.** A new clip format exports every frame of the In→Out range (or every Nth, or a
  target frame rate) as numbered PNGs in a new folder. The Auto Stitch window can export the
  frames a stitch used, with a `frames.json` describing where each one sits.
- **MCP:** `ai_run` and `models_list` for background removal, image support in `media_open`,
  PNG frame exports, and stitch details in `jobs_get`.

### Fixes

- **Auto Stitch follows curving pans** instead of cutting them short, and splits a fast whip
  pan off from a slower pan next to it instead of rejecting both.
- **Windows:** GIF exports through MCP failed when gifsicle was enabled (long `\\?\` paths).
- **Windows:** an export to the Desktop could leave a staging folder that Explorer showed but
  couldn't open or delete.
- Media tools are detected in the background, so the window opens faster.

### Notes

- The AI helper on macOS needs macOS 13.4 or later; the rest of weebshot still runs on 12.

## 0.5.0 — 2026-11-15

This release adds optional local automation, searchable settings, and more capable Auto
Stitch, along with fixes for subtitles, playback, exports, and updates.

### New features

- **MCP automation and headless operation.** Inspect videos, find shots with contact
  sheets and scene detection, extract screenshots, export clips, and create stitched
  PNGs or layered PSDs. Clients can prepare a selection in the running editor or work
  without a display. Integration is **off by default**. GUI attachment supports Linux
  and macOS; headless mode also supports Windows.
  [Setup and examples](https://github.com/Melanpan/weebshot/blob/v0.5.0/docs/mcp.md).
- **Searchable settings.** Six categories, search that jumps to the matching control,
  copyable commands and paths, and confirmations before replacing shortcut assignments.
- **More stitch methods.** **Shift, scale and rotation** handles camera roll and zoom;
  experimental **Layered (two planes)** separates foreground and background motion.

### Better Auto Stitch

- **More useful automatic selection.** Automatic tries other nearby pans if the closest
  movement cannot be stitched, and looks past very small results for a larger pan. It
  also finds movement that starts at the beginning of a newly opened clip.
- **A usable result from a mixed selection.** If a marked range cannot be stitched whole,
  Stitch Selection uses the largest pan inside it and shows **Marked range shortened**.
- **Smoother lighting at seams.** **Even out lighting between frames** is on by default.
  It matches broad colour differences while retaining source lines and texture, and
  avoids jagged colour patches when a beam, glow, or haze changes during a pan.
- **Force a result when alignment fails.** This optional setting builds a rough stitch
  from best-guess shifts. The preview is clearly marked **Forced · unverified**; export
  a PSD to adjust the frames and masks by hand. It is off by default, available in the
  Stitch tab and under **Options → Export → Auto Stitch**, and exposed as `force` in MCP.
- **Faster failures and clearer feedback.** Analysis frames are decoded once and shared
  between attempts. Alignment errors explain what failed and suggest what to try next;
  results less than 10% larger than one frame are marked in the preview.
- **Larger editable PSDs.** Save PSD accepts up to 64 megapixels of source layers—about
  thirty full-HD frames, up from about thirteen.

### Fixes and reliability

- **Subtitle editing preserves other events and layers.** Hidden, malformed, and duplicate
  events survive edits; retiming keeps ASS overrides. Overlapping subtitle lines appear
  on a second timeline row instead of covering each other. Preview files now use private,
  isolated temporary directories and are removed when no longer needed.
- **Playback and seeking.** Opening another video resets preview zoom. Files are reported
  as loaded only after mpv finishes loading them, and failed loads show an error. The
  newest seek target wins without losing its requested precision.
- **Timeline scrubbing.** Dragging the playhead inside an In/Out selection scrubs the video
  instead of moving the whole selection.
- **Exports and cleanup.** Clip height limits no longer enlarge cropped video when
  Anime4K is off. Screenshot frame selection retains fractional timing, waveform decoding
  handles partial sample reads, and shutdown cancels exports and allows workers time to
  clean up.
- **More reliable updates.** Downloads and helper scripts use isolated temporary
  workspaces. Failed preparations clean up automatically. The Windows helper preserves
  non-ASCII paths, waits without needing console input, limits copy retries, reports
  copy failures, and cleans up before exiting with the correct result.
- **MCP can be disabled and re-enabled during exports.** Its ownership lock is released
  explicitly, avoiding a false “Another Weebshot GUI owns the MCP bridge” error while
  FFmpeg is being launched.

### Linux window behaviour

File-manager drops now open videos, and Options/Help windows open in front of the editor.
Weebshot uses **XWayland when available** to support these actions. Set
`WEEBSHOT_WAYLAND=1` to opt into native Wayland; file drops remain unavailable there.

### Downloads

| Platform | Package |
| --- | --- |
| Windows x64 | [ZIP](https://github.com/Melanpan/weebshot/releases/download/v0.5.0/weebshot-windows-x64.zip) — unzip and run `weebshot.exe` |
| Linux x86_64 | [AppImage](https://github.com/Melanpan/weebshot/releases/download/v0.5.0/weebshot-x86_64.AppImage) |
| Fedora x86_64 | [RPM](https://github.com/Melanpan/weebshot/releases/download/v0.5.0/weebshot-x86_64.rpm) — install or upgrade with `sudo dnf install ./weebshot-x86_64.rpm` |
| macOS Apple Silicon | [ZIP](https://github.com/Melanpan/weebshot/releases/download/v0.5.0/weebshot-macos-arm64.zip) |

The packages include the media tools and Anime4K helper. Windows and AppImage users can
update through **Help → Check for updates…**; Fedora RPM and macOS users should download
and install the new package. [Installation and update instructions](https://github.com/Melanpan/weebshot/blob/v0.5.0/docs/install.md).

## 0.4.0 — 2026-11-11

### New

- **Anime4K 2× upscaling** for screenshots, clipboard images, and MP4, MKV, WebM, GIF,
  and animated WebP clips. Cropping and subtitles are applied before upscaling; clip height
  limits are applied afterwards. Screenshot and clip choices are saved separately and start off.
- **ACNet and ARNet models**, each with Fast, Balanced, and Slow presets, plus Neutral,
  Denoise, Line restoration, and Line restoration + denoise variants. ACNet Balanced is the default.
- **Auto, GPU, and CPU upscaling** through the bundled Anime4KCPP helper. Auto tries a
  compatible OpenCL GPU and reports CPU fallback in Queue and Logs; CPU needs no GPU driver.
  Upscaling is independent of the hardware video encoder. Jobs support progress, cancellation,
  and retry, while preserving clip timing, audio selection, looping, and file-size targets.
- **Auto Stitch** reconstructs artwork revealed by horizontal, vertical, and small diagonal
  camera pans. Use **Shift+S** to discover the pan around the playhead, or mark In/Out and use
  **Stitch Selection** (**Alt+Shift+S**). With both marks set, either action uses that exact range.
  Actions are available in the Stitch tab, Export menu, and video/timeline context menus.
- **Stitch methods and controls**: Automatic, Single translation, Two vertical layers with
  an optional manual divider, Shift and scale for pans with a uniform zoom, and experimental
  Layered motion with foreground/background priorities. Frame spacing, analysis rate, search
  window, and short-pause handling are configurable.
- **Full-resolution stitch preview and PNG export**, with zoom/pan, Fit, output dimensions,
  confidence, camera direction, actual time range, and expandable warnings about omitted frames,
  search limits, and layer joins. Non-square pixel aspect ratios are retained in PNG metadata.
  Stitch jobs share the background export worker and support progress, cancel, and retry.
- **Choose stitch source frames** using thumbnails and include/exclude controls. Apply the
  selection to recompose in the background using the existing alignment, or select all, deselect
  all, and revert changes. A failed or cancelled rebuild preserves the previous preview.
- **Photoshop PSD export** with aligned source frames on separate layers, timestamped layer
  names, editable seam masks, and a merged image matching the PNG. Two-layer stitches export
  each side separately; oversized PSD requests report the memory limit.
- **A reorganised sidebar** with Capture, Stitch, Media, Queue, and Logs tabs. Capture separates
  Screenshot and Clip settings; Media groups track selection and file information. The selected
  tab is restored at launch, and Capture and Stitch share the output folder.
- **Copy images and exported files to the clipboard**: screenshot images (**Ctrl+Shift+C**),
  completed clip files (**Shift+E**), and full-resolution stitch images (**Alt+C**), with buttons
  and rebindable shortcuts. Screenshot copying follows crop, subtitle, and Anime4K settings;
  Both copies the subbed image. Clip copying waits for every requested variant to finish and
  leaves the clipboard unchanged if any export fails or is cancelled.
- **MP4/MKV stream copy**: choose **Encoding → Copy** to preserve the original compressed
  video and selected audio without re-encoding. Cuts start at the preceding keyframe, source
  codecs must fit the container, and subtitles are omitted. The mode is remembered; switching
  back to Re-encode restores the existing processing settings.

### Improved

- Capture shortcuts stay visible in narrow sidebars. Playback controls adapt to two rows and
  horizontal scrolling when space is limited, keeping buttons from overlapping or disappearing.
- Stitch alignment tolerates limited foreground animation, rejects unreliable poses using
  line-art agreement, and places overlap seams away from moving regions where possible.
  Translation-only stitching preserves individual source pixels instead of averaging overlaps.
- Stitch analysis uses adaptive sampling, bounded searches, scene/motion rejection, and
  nonadjacent alignment checks. Preview details explain the retained stable sequence and limits.
- Cached alignment reference pyramids and reduced repeated pixel scoring speed up stitching.
  PNG export writes pixel-aspect metadata in one pass instead of copying large images twice.
- Release builds show info, warnings, and errors in Logs by default; debug messages remain
  available through the level filter. Logs cache filtered rows, and Queue reads completed file
  sizes once instead of on every repaint.
- Saved screenshots now use a gentle single ding instead of the shutter sound. Screenshot
  format labels use **JPEG** consistently.
- Refreshed built-in help and README screenshots explain the sidebar, clipboard actions,
  Auto Stitch, stream copy, upscaling models/devices, and source-build requirements.

### Fixed

- **Backward scrubbing and screenshots with hardware decoding**: use CPU-readable decoder
  output and avoid Vulkan Video copy paths that could hang on NVIDIA during backward seeks.
  Pause and hardware-decoding changes are asynchronous, and seek completion uses observed
  positions instead of blocking the UI on synchronous decoder queries. Logs identify the decoder.
- **Stale file state**: opening a video resets duration, dimensions, codec, frame rate, position,
  and seek state before the new metadata arrives, preventing thumbnails from using the previous
  file's aspect ratio or frame grid.
- **Closing a video** now stops shuttle/range playback and releases its thumbnail and waveform
  workers, caches, and timeline state. Thumbnail eviction also works in the keyframe overview
  of long files. Completed jobs release captured screenshot and retry data they no longer need.
- **Loop export memory use**: MP4, MKV, and WebM encode once and repeat the encoded packets,
  rather than retaining full-resolution decoded frames in RAM. GIF/WebP loop buffers are sized
  to the actual animation frame count.
- **Temporary-file usage and cleanup**: large encode intermediates, two-pass logs, palettes,
  and Anime4K's lossless FFV1 videos are staged beside the destination instead of filling a
  RAM-backed system temporary directory. Per-job scratch directories are cleaned up on success,
  failure, and cancellation. Unix scratch directories use private permissions.
- **Edited subtitle exports** snapshot the current ASS data for the queued job and materialise
  it in that job's scratch directory, avoiding persistent temporary subtitle files.
- **Output collisions and partial files**: queued outputs reserve their filenames, so repeated
  exports cannot choose the same name before the first job finishes. Clip exports are published
  only after successful completion; cancellation does not leave a partially encoded final file.
  Stitch/image saving uses sibling staging files and rejects the open source video as a destination.
- **Subtitle timeline interaction** no longer gets stuck when the track changes or a cue is
  deleted during an inline edit; stale editing and selection state are cleared or adjusted.
- **Cropped screenshots** avoid unsigned coordinate underflow at preview edges. FFmpeg-rendered
  PNG screenshots are explicitly 8-bit, matching player screenshots even with 10-bit sources.
- **Stitch previews** no longer remain collapsed to a title bar after restoring older window state.
- **Stitch range decoding** skips unused preroll and stops after the last selected frame instead
  of continuing toward the end of the episode. Decoder timeouts measure inactivity, allowing
  slow decodes to continue while they are making progress.
- **Stitch alignment drift and early animated poses** no longer force unreliable frames into
  the result. Previews report omitted frames and their actual covered range, and explicit ranges
  containing a scene cut are rejected rather than silently shortened.
- **Update checks and downloads** now have connection and transfer timeouts so a stalled
  request cannot leave the updater busy indefinitely.
- **Tool redetection** waits until exports and stitches have finished before replacing their worker.
  Anime4K two-pass analysis and GIF processing avoid opening an unused source audio input.
- **Windows build checks** no longer fail on Unix-only scratch-directory mutability warnings.
- **macOS release tests** now use Homebrew's library search path so the test executable can
  link the installed libmpv before packaging.

### Builds and verification

- **Fedora RPM** added as a v0.4.0 release asset and to future release builds. It includes the
  tested bundled media runtime, installs the launcher/menu entry/icon, and supports dnf
  installation, upgrades, and removal. Fedora container checks verify installation, codecs,
  CPU upscaling, installed-launcher GUI exports, package integrity, and removal before publication.
  Fedora supplies the matching core/X11 keyboard libraries to avoid a mixed-library shutdown crash.
  RPM revision **0.4.0-2** fixes owner-only runtime directories and writable library modes;
  files are root-owned and readable by desktop users, and GUI tests run as an unprivileged user.

- Windows, Linux AppImage, and macOS Apple Silicon packaging now build and bundle the
  Anime4KCPP helper, its required runtime libraries, and dependency licence notices, and probe
  the packaged CPU backend. Source builds document the separate CMake helper build and a
  CPU-only option; plain `cargo build` still builds the Rust app alone.
- Release workflows run the test suite on all three platforms before packaging. Linux CI installs
  FFmpeg so generated-media tests execute rather than skip.
- Linux CI and release builds use a public Ubuntu mirror outside the affected `ubuntu.com`
  DNS zone instead of the hosted image's unreliable Azure mirror, and stop when package indexes cannot be refreshed instead of
  continuing with stale indexes and stalled package downloads.
- Added synthetic stitch reconstruction and real-FFmpeg regression fixtures for translation,
  layered motion, zoom, composition, PNG aspect metadata, frame selection, and export safety.
  Added stream-copy packet checks, settings/output-name regressions, a hardware-decoder
  backward-seek/screenshot regression, and Anime4K format/timing/subtitle/cancellation coverage.
- Validated the Windows package in a Windows 11 VM: 92 regular tests and both optional Anime4K
  integration tests passed, alongside Clippy and formatting. CPU/GPU/Auto upscaling, paths with
  Japanese characters/spaces/apostrophes, GUI playback, and GIF/WebM exports passed. Real anime
  clips and screenshots also passed 2× upscaling, frame/timestamp checks, and MP4/WebM/GIF
  encoding/decoding, including 1080p-to-4K output.

## 0.3.1 — 2026-11-04

### New
- **Load subtitle file…** (*File* menu, **Ctrl+Shift+O**, or the *Load…* button next to the
  Subtitles track in the inspector) lets you pick any subtitle file and have it selected as the
  active track — for files mpv's automatic same-named matching doesn't catch.

## 0.3.0 — 2026-10-28

### New
- **Edit subtitles on the timeline** — right-click a line to edit its text or delete it, or drag
  its body/edges to retime it. Click a line to select it (shown outlined); **Delete** then removes
  the selected line. Edited lines keep their original font, color and position — only the touched
  line's text loses its per-character ASS overrides (bold/italic mid-line, etc). The preview and
  exports burn in the edits.
- **Save subtitles as…** exports the current (possibly edited) subtitle track to a standalone
  `.ass` file.
- **Loop** export option: repeat a clip's content 1–20 times in the output file, for making loop
  videos.
- **Play In→Out** (**Ctrl+Space**) and **Play to Out** (**Shift+Space**) preview the marked range
  without turning on Loop — the first plays the whole range from the top, the second plays from
  wherever you are to the Out point.

### Fixed
- Japanese and other CJK subtitle text now renders in the timeline and the inline editor (a Noto
  Sans JP fallback font is bundled).
- Keyboard shortcuts no longer fire while typing in a text field (e.g. the subtitle editor).

## 0.2.0 — 2026-10-26

### New
- **Match preview (zoom)** — zoom into the preview and export only what you see: an option in
  both the Screenshot and Clip sections (off by default). Burned-in subtitles keep their normal
  size at the bottom of the crop, like in the preview.
- **Preview zoom controls** under the viewer: zoom out / zoom % (with presets) / zoom in, and the
  shortcuts **Ctrl+=**, **Ctrl+−** and **Ctrl+0** (fit). Ctrl+wheel over the picture still zooms at
  the pointer.
- **Dragging In/Out is clearer** — while you drag a marker (or the whole range) the viewer gets a
  yellow frame and a label: *IN POINT* / *OUT POINT* / *MOVING IN → OUT*, with timecode and frame.
- The **title bar shows the open file**.
- **Frame rate cap** for clips: keep the original or limit to 60–12 fps.

### Improved
- Better **default layout**: the timeline fits its lanes exactly, the side panel is wider, and the
  window opens maximized the first time.
- Files now **open paused**, and subtitle timings load first so the subtitle lane appears quickly.
- **Animated WebP** looks better (higher quality, fed RGB) and has its own *Size* setting,
  defaulting to 720p; the GIF size warnings no longer show for WebP.
- It's **Weebshot** with a capital W now, everywhere you read it.
- Docs: new screenshots, example WebM and GIF in the README.

### Fixed
- **macOS**: the app wouldn't start on macOS 15.4 or newer (duplicate library search paths after
  bundling).
- **macOS**: burning in subtitles didn't work — the bundled ffmpeg is now a build with libass.
- **Copy** in the Logs tab and Ctrl/Cmd+C now work (clipboard support was missing).

## 0.1.0 — 2026-10-26

First release: frame-accurate screenshots and WebM/MP4/MKV/GIF/WebP clips with subtitles burned
in, left out or both; timeline with thumbnails, waveform and subtitle lane; shuttle and J/K/L;
fit-into-file-size; GIF optimisation; GPU encoding; export queue; themes; rebindable shortcuts;
built-in docs; self-updating. Windows, Linux (AppImage) and macOS (Apple Silicon) builds.
