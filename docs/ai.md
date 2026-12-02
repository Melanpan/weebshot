# AI tools

The **AI** tab runs optional models on your own computer. Nothing is uploaded: the models are
downloaded once and then work offline.

The first model is **BEN3** (Background Erase Network), which cuts the subject out of a frame
and gives it a transparent background.

## Installing a model

Models are large, so weebshot doesn't ship them. In the **AI** tab, click **Install** next to a
model. The download (about 415 MB for BEN3) appears in the **Queue** tab, where you can cancel it.
After downloading, weebshot checks every file against its known checksum before using it.

If you already have the model files, for example on a machine without internet access, use
**From folder…** and pick the folder that contains them.

Each model has its own licence, linked from the tab. BEN3 is fine-tuned from Meta's DINOv3, so its
weights come under the [DINOv3 License](https://github.com/facebookresearch/dinov3/blob/main/LICENSE.md).
It allows personal and commercial use but restricts some uses, such as military applications.

Models are stored per user:

| System | Folder |
| --- | --- |
| Linux | `~/.local/share/weebshot/models` (or `$XDG_DATA_HOME/weebshot/models`) |
| Windows | `%LOCALAPPDATA%\weebshot\models` |
| macOS | `~/Library/Application Support/weebshot/models` |

**Remove** deletes an installed model. It is unavailable while the Queue is busy.

## Removing a background

1. Choose the **Source**:
   - **Current frame**: the frame on screen. If **Match preview (zoom)** is on in the Capture
     tab, only the visible part is used.
   - **In→Out**: every frame of the marked range (see [Clips](clips.md) for marking).
   - **Stitch result**: the last finished [stitch](stitching.md).
2. Choose the **Background**: **Transparent**, or a solid **Colour**, for example green for
   keying in a video editor.
3. Click **Remove Background** ([B](key:AiRun)). For a single frame or a stitch, **Copy**
   ([Shift+B](key:AiCopy)) puts the result on the clipboard instead of saving it.

Results are saved to the output folder with `_cutout` added to the usual name. **Also save the
mask** adds a greyscale `_mask.png` that you can use as a matte in other programs.

Subtitles are never burned into AI results: the model works on the clean frame.

### Ranges

For an In→Out range, choose the **Output**:

| Output | Result |
| --- | --- |
| WebM | VP9 video with transparency, plus the source audio. Plays in browsers and imports into most editors. |
| APNG | An animated PNG with transparency. Large, but lossless. |
| GIF | Uses the GIF frame rate and height from [GIFs](gifs.md). Edges are hard because GIF has no partial transparency. |
| PNG frames | Numbered PNGs in a new folder, named like [Clip → PNG frames](clips.md), plus a `_mask` folder if you asked for masks. |

Every frame goes through the model, so ranges take a while. Expect about a second per frame on a
GPU and several seconds per frame on a CPU. The tab shows how many frames the range has.

## GPU or CPU

**Device** chooses where the model runs:

- **Auto** (recommended) uses the GPU through WebGPU (Vulkan on Linux, Direct3D 12 on Windows,
  Metal on macOS) and falls back to the CPU if the GPU can't run it. It also uses the CPU when
  the only "GPU" is a software renderer (common in virtual machines and remote desktops), which
  would be many times slower.
- **GPU** fails rather than falling back.
- **CPU** always uses the CPU.

The AI tab shows which GPU was found, and the Logs tab shows which device each run used.

## Troubleshooting

- **"The AI helper (weebshot-infer) is missing"**: the models run in a separate helper program
  that ships with packaged builds. When building from source, see `CONTRIBUTING.md`.
- **Install failed**: check the Logs tab. If the download was interrupted, click **Install**
  again. A damaged install shows **Incomplete** and can be reinstalled the same way.
- **Slow**: check the Logs tab for "Running model (CPU)". If your GPU should work, update its
  driver.
