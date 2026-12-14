# Auto Stitch

Reconstruct a larger illustration from a camera pan, entirely on your computer.
Both stitch actions use the same alignment and PNG export engine. They differ in
how they choose the video range:

| Action | Range used | Default shortcut |
| --- | --- | --- |
| Auto Stitch | Discovers the pan around the playhead, unless In/Out marks are set | [Shift+S](key:AutoStitch) |
| Stitch Selection | Uses the timeline's In/Out range; requires both marks | [Alt+Shift+S](key:StitchSelection) |

**When both In and Out are set, the two actions behave identically.** Clear the
marks with **Mark → Clear In/Out** ([Alt+X](key:ClearInOut)) to use automatic
discovery. A single mark must be completed or cleared before either action runs.

## Automatic workflow

Open a video, place the playhead inside a pan, clear any In/Out marks, and choose
**Auto Stitch** on the **Stitch** tab. It is also available under **Export → Auto Stitch**
and in the video context menu. Weebshot
searches backward and forward from the playhead, then opens a preview of the result.

## Stitching a specific range

Mark **In** ([I](key:SetIn)) and **Out** ([O](key:SetOut)) around the pan, then choose
**Stitch Selection** on the **Stitch** tab, or right-click the timeline and choose
**Stitch Selection**. Stitching stays inside that range. Use this when automatic
discovery misses the intended section or you want only part of a pan.

## Finding stitchable scenes

To see where an episode has pans worth stitching, open the **Stitch** tab and choose
**Search whole video** under **Find stitchable scenes**, or press
[Ctrl+Shift+S](key:FindScenes). It is also under **Export → Find stitchable scenes…**.
The search runs in the background on its own, so you can keep working and even stitch
scenes it has already found. **Cancel** stops it and keeps what it found so far.

- **Quick** finds camera pans from motion alone. It takes about a minute for an episode,
  mostly decoding. Some of what it lists won't stitch: scrolling credits, zooms, or a
  character changing pose while the camera moves.
- **Thorough** also stitches each pan it finds, one after another, and lists only those
  that succeed, with the output size, frame count and confidence. Expect a few minutes
  per episode. **Show … that could not be stitched** lists the others; hover the red
  note to read why.

Each scene is listed with its time range, direction, length and how many frames of
artwork it reveals (*1.7× frame* is a stitch 1.7 frames wide or tall). The picture is
a rough panorama put together from the analysis frames, or the real result once a
thorough search has stitched it. The rough one is blurry and can show bands where frames
overlap; it is there to judge framing, not quality. Hover it for a larger view. Sort the list in time order
or largest first.

- **Click a scene** to go to it; the timeline zooms to its range.
- **Stitch** marks the scene as In/Out and runs **Stitch Selection** ([Alt+Shift+S](key:StitchSelection)).
- **Mark In/Out** only marks it, so you can adjust the range first.

Selecting a scene, from the list, the lane or with [Alt+↑](key:PrevScene)/[Alt+↓](key:NextScene),
pauses and shows its whole panorama in the player, so you can flip through the scenes
like a gallery. Double-click the panorama to stitch it. The bar at its top has
**Stitch** and **Mark In/Out** too; hold
**Hold for video** to compare with the video frame. Playing, seeking, **×** or Esc go
back to the video. To only jump to scenes, untick **Show the panorama when selecting a
scene**.

The scenes also appear as blocks in a **Pans** lane on the timeline: click one to go to
it, double-click to mark it as In/Out, or right-click for **Stitch this scene…**.
[Alt+↑](key:PrevScene) and [Alt+↓](key:NextScene) jump to the previous and next scene.
While the Stitch tab is open, Page Up/Page Down step through the list in its current
order, and Home/End go to its first and last scene.
Results stay until you open another file or search again. Moving In/Out edges snaps to
scene edges as it does to subtitle lines.

## Preview and saving

The preview header shows the output dimensions, selected frame count, camera
direction, alignment confidence, and actual time range. Expand the amber warning
row to read why frames were omitted or the search limit was reached. **Details**
contains the full reconstruction notes and preview information. It starts fitted to
the window. Previews larger than 2,048 pixels are reduced for display. PNG exports
use the reconstruction's full resolution. Drag to pan, scroll or use the zoom buttons above the image, and choose **Fit**
to reset. The zoom multiplier is relative to the fitted view.
**Save PNG…** in the bottom-right corner opens a destination dialog using your screenshot output directory
(or the video's directory). Saving copies the exact native-resolution PNG behind
the preview; the video remains untouched.

**Copy** beside the save buttons, or [Alt+C](key:CopyStitch), copies the full-resolution
stitch as an image for pasting into another application. Apply frame-selection changes
before copying.

**Save PSD…** writes a Photoshop document with the aligned frames on separate
pixel layers and the overlap seams on editable layer masks. The two-vertical-layer
method exports each side of a frame on its own layer. Layer names show source
timestamps. Open the PSD, select a mask thumbnail, and paint white to reveal
more of that frame or black to hide part of it. The PSD also includes a merged
image that matches the PNG. Apply any frame selection edits before saving.
PSD export holds every layer in memory and is limited to 64 megapixels of
layers, about thirty full-HD frames (rotated frames take more). Beyond that,
untick some frames or shorten the range.

**PNG frames** exports frames as numbered PNG files into a new folder beside the
other stitch outputs, through the **Queue** tab:

- **Export used frames** saves the source frames this stitch is built from (the
  included ones, after frame selection), at native resolution, named by timestamp
  (`…_frames_00m03s128.png`). A `frames.json` next to them lists each file with its
  time and `x`/`y`: where the stitch placed the frame's top-left corner, in source
  pixels. Layering the frames at those offsets rebuilds the stitch's canvas, which
  makes them a starting point for stitching or fixing by hand in another editor.
  For scale/rotation and two-layer stitches the offsets are approximate (the file
  says so).
- **Export range to frames** saves every frame of the stitch's covered time range,
  using the **PNG frames** options from **Capture → Clip** (every Nth frame / target
  fps and resolution); see [Clips](clips.md). Files are numbered by source frame.

Apply frame-selection changes before exporting frames.

**Retry** repeats the last stitch using the latest stitch settings. If the same
video is still open and both In/Out marks are set, it uses those current marks.
Otherwise it keeps the previous range or automatic search position. Seeking to a
new playhead position or clearing marks does not change an existing Retry request.
To start a fresh automatic search, close the preview, clear In/Out, move the
playhead, and activate **Auto Stitch** again.

## Choosing the source frames

Expand **Frames** above the image to see the aligned source-frame thumbnails and
video timestamps. Click a thumbnail or its checkbox to include or exclude it.
Excluded thumbnails are dimmed. Hover a thumbnail for a larger view of the pose.

Use **Apply frame selection** in the footer to rebuild the preview. This reuses
the solved alignment and runs composition in the background; it does not repeat
pan detection. The output dimensions, time range and frame count update after the
rebuild. Saving is available once the changes have been applied, so the exported
PNG always matches the displayed selection.

**Select all** restores all listed candidates, **Deselect all** lets you start
with an empty selection, and **Revert changes** returns to the last applied
selection. Include at least two overlapping frames. If removing intermediates
leaves a gap, include an intermediate frame and apply again. A failed or cancelled
rebuild keeps the previous preview available.

The strip contains the usable frames chosen by adaptive selection, within the
retained stable pan. Automatically rejected frames with no reliable placement are
not offered. To analyse another section, adjust In/Out and retry. **Retry** repeats
detection and resets the frame choices; **Apply frame selection** edits the current
stitch only.

Stitch jobs share the background export worker with clips. The stitch window
shows queued state and progress for decoding, discovery, alignment and composition.
Playback, seeking, and editing remain available. **Cancel** stops the job;
closing the window also cancels it. Temporary PNGs are removed when discarded or
when the application exits normally.

## Settings

Adjust the method and **Advanced** settings on the **Stitch** tab. The playhead discovery window is
available in **Options → Export → Auto Stitch**.

| Setting | Default |
| --- | --- |
| Stitch method | Automatic |
| Frame spacing | 8% of a frame in camera travel |
| Analysis rate | 8 frames/second, adaptive except for Two vertical layers |
| Search in each direction | 15 seconds (6 seconds first, widened when the pan reaches that limit) |
| Allow short pauses | Enabled (up to 0.75 seconds) |
| Force a result | Off |
| Even out lighting between frames | On |
| Remove credits fixed on screen (Layered only) | Off |

**Automatic** tries single translation first. If ordinary alignment fails, it can
fall back to two vertical layers, then to shift, scale and rotation. **Single translation** uses one shift per
frame for artwork that moves together. **Two vertical layers** aligns the left
and right sides independently across the whole search window or marked range.
Use a tight In/Out range and, if the split is visible in the artwork, set the
divider as a percentage from the left edge. Leave the divider automatic to try
the midpoint and thirds. **Shift, scale and rotation** is for artwork that pans
while the camera zooms or rolls (tilts sideways). It finds the pan the same way as
Automatic, or uses your In/Out range. Frames are scaled and rotated into the first
frame's orientation, so the exported image includes resampled pixels and can have
transparent, stepped edges where rotated frames do not overlap.
**Layered (two planes)** is for a character that pans at a different speed from
the scenery behind it, in any direction. It finds the pan like Automatic, or uses
your In/Out range. The background and the character are stitched separately,
then the character is placed as it was at the middle of the pan, so areas hidden
behind it are filled in from other frames. A face or hand that animates comes
from a single moment. Parts of the character that only appear in other frames
show the pose from those frames. Crowds and scenes with more than two depths can
look worse than with Automatic; the method reports when it finds only one
motion. A character the camera follows, staying almost still on screen while
the scenery pans, counts as the second plane too. Credits or captions fixed on
screen are kept still where they are and appear once. With **Remove credits fixed
on screen** they are left out and the scenery behind them is filled in from other
frames, like a hand-made panorama. A character the camera follows without moving
at all looks the same and would be removed too, so the option is off by default.
**Save PSD…** puts each frame's background and character on separate
layers, with the character layers on top. The preview's **Details** menu shows
the method used.

Lower **Frame spacing** to include more source frames and increase overlap
between successive selections. Raise it to process fewer frames when there is
ample overlap. Choose **Retry** after changing these settings.

The initial version always uses high quality native-resolution composition and
PNG output. Subtitle tracks and preview crops are excluded. Subtitles already
encoded into the video cannot be removed.

## Best results and limits

Use static artwork with a horizontal or vertical pan, or a small diagonal
translation. The matcher tolerates limited foreground animation and compression
noise. If ordinary alignment fails, Weebshot can try aligning two side-by-side
regions that pan vertically at different speeds. The preview warns when this is
used and shows the height covered by both regions. Inspect the join before saving.
Use In/Out marks around the pan if the automatic search window includes other shots.

Shift, scale and rotation supports a uniform zoom and camera roll of up to about
20° between compared frames, on one plane. Perspective changes and automatic
separation of overlapping silhouettes remain unsupported.
Confidence measures agreement with the selected motion model. Inspect faces, line art, and overlaps before saving.
Pixels in overlaps come from individual source frames, without repeated averaging.
Many shots carry lighting that is fixed to the screen instead of the artwork (a glow,
a vignette, a haze gradient), so the same artwork is a few levels brighter in one frame
than in the next and each seam would show as a faint band. **Even out lighting between
frames** (Advanced, on by default) shifts each frame's broad colour to match the frames
already placed. Lighting that changes during the shot, such as a coloured beam fading
out, is joined smoothly at each seam instead, so later frames keep their own light.
Lines and texture are untouched; turn it off to keep every pixel exactly as in the source.
Overlap boundaries favour matching areas and avoid connected moving regions where
possible, reducing cuts through changing poses.
Diagonal paths can leave transparent corners.

Scene cuts, poor detail, direction reversals, insufficient overlap and unreliable
native-resolution matches stop processing when no stable sequence remains. If a
pose change invalidates only part of the pan, Weebshot keeps the connected stable
sequence and warns about omitted frames. The displayed time range describes the
actual result, including for an In/Out selection; it never searches outside your
selection. Automatic discovery ends at cuts, incompatible motion or long holds;
short pauses are allowed. If a
search limit is reached, a warning explains that the pan may continue. Use a manually
marked range when discovery misses the desired section. If a marked range contains
a cut, a hold or frames that cannot be matched, Weebshot stitches its longest
coherent pan and the preview shows **Marked range shortened** with the covered times.
The same happens when the range as a whole cannot be stitched, for example because
it holds two movements in different directions: the pans inside it are tried,
largest first.

**Force a result** (off by default) changes what happens when every check above
refuses. Instead of an error, Weebshot places the frames of the shot under the
playhead (or the shot that moves most inside a marked range) by each pair's
best-guess shift, without verifying that the artwork agrees. It never joins two
shots across a cut. The preview is marked **Forced · unverified**; expect seams and
doubled artwork, and save as PSD to move and mask the frames by hand. A stitch
that passes the normal checks is unaffected by this setting.

Limits: a selection of 60 seconds, 1,000 analysis samples, 96 selected source frames,
16 megapixels per source frame, and a 32 megapixel output with at most 16,384 pixels
on either edge. A decoder invocation times out after 120 seconds without output. Shorter ranges
reduce processing time and memory use. Analysis is downscaled. Composition uses source pixels for translation-only
methods and resamples frames for Shift, scale and rotation. FFmpeg applies source orientation. Non-square source pixels
are displayed at their source aspect ratio and saved with PNG pixel aspect metadata;
some image viewers ignore this metadata. HDR colour fidelity is not supported in
this initial version.

## Performance and troubleshooting

Stitching runs locally on the CPU. Processing time depends on video resolution,
codec, range length, storage speed, and the number of selected frames. A stitch
can also wait behind a clip export in the shared worker; the preview then shows
**Queued with exports**. Stitching uses CPU processing independently of the playback hardware-decoding setting.
For source builds, use `cargo run --release` for normal performance; debug builds
are slower at image processing.

If the actions seem identical, check the In/Out marks first. If discovery fails,
mark a short range around one continuous pan and use **Stitch Selection**. If the
result covers less time than requested, read the omitted-frame warning: pose
changes or unreliable alignment can leave only part of the range usable. If no
stable sequence remains, processing ends with an error. See the **Logs**
tab for technical details when reporting a persistent failure.
