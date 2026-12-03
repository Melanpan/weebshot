# AI tools

The **AI** tab runs optional models on your own computer. Nothing is uploaded: the models are
downloaded once and then work offline.

The first model is **BEN3** (Background Erase Network), which cuts the subject out of a frame
and gives it a transparent background.

![The original frame on the left, the cutout on the right](images/ai-before-after.jpg)

## Installing a model

Models are large, so weebshot doesn't ship them. Install them in *Options → AI models* (or click
**Manage models…** in the AI tab), with **Install** next to a model. Until a model is installed,
the AI tab offers the same Install buttons. The download (about 415 MB for BEN3) appears in the
**Queue** tab, where you can cancel it. After downloading, weebshot checks every file against its
known checksum before using it.

If you already have the model files, for example on a machine without internet access, use
**From folder…** and pick the folder that contains them.

Each model has its own licence, linked from the tab. BEN3 is fine-tuned from Meta's DINOv3, so its
weights come under the [DINOv3 License](https://github.com/facebookresearch/dinov3/blob/main/LICENSE.md).
It allows personal and commercial use but restricts some uses, such as military applications.

Models are stored per user, unless you choose another **Models folder** in *Options → AI models*
(models already installed aren't moved):

| System | Folder |
| --- | --- |
| Linux | `~/.local/share/weebshot/models` (or `$XDG_DATA_HOME/weebshot/models`) |
| Windows | `%LOCALAPPDATA%\weebshot\models` |
| macOS | `~/Library/Application Support/weebshot/models` |

**Remove** deletes an installed model. It is unavailable while the Queue is busy.

## Choosing a model

Installed models appear at the top of the AI tab (as a drop-down once there are many). Each model
keeps its own settings, so switching models never mixes up their options.

## Removing a background

1. Choose **BEN3** and the **Source**:
   - **Current frame**: the frame on screen. If **Match preview (zoom)** is on in the Capture
     tab, only the visible part is used.
   - **In→Out**: every frame of the marked range (see [Clips](clips.md) for marking).
   - **Stitch result**: the last finished [stitch](stitching.md).
   - **Image**: shown instead of *Current frame* when a picture is open. Open an image file, or
     paste one with Ctrl+V (see [Pictures](getting-started.md#pictures)).
2. Choose the **Background**: **Transparent**, or a solid **Colour**, for example green for
   keying in a video editor.
3. Click **Remove Background** ([B](key:AiRun)). For a single frame or a stitch, **Copy**
   ([Shift+B](key:AiCopy)) puts the result on the clipboard instead of saving it.

### Preview

**Preview** ([Ctrl+B](key:AiPreview)) tries the model on the paused frame without saving
anything. The result appears in the AI tab and, with **In player** on, over the video. Hold
**Hold to compare** on the video to see the original frame. The preview follows the frame while
paused, so you can step through a scene to check it, and background changes show instantly.
Click **Preview** again or **×** to close it.

Results are saved to the output folder with `_cutout` added to the usual name. **Also save the
mask** adds a greyscale `_mask.png` that you can use as a matte in other programs.

### Layered PSD

**PSD** ([Alt+B](key:AiPsd)) saves a `_cutout.psd` instead, for a single frame or a stitch. It
holds the untouched image as a layer named *Cutout*, with the model's mask as its **layer mask**,
so you can fix the edges in Photoshop, Krita, GIMP or Photopea by painting on the mask. No pixels
are thrown away: disable the mask to get the original frame back. With a **Colour** background,
a *Background* layer of that colour sits underneath. Programs that ignore layers show the same
result as the PNG.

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

**Device** in *Options → AI models* chooses where every model runs:

- **Auto** (recommended) uses the GPU through WebGPU (Vulkan on Linux, Direct3D 12 on Windows,
  Metal on macOS) and falls back to the CPU if the GPU can't run it, including when the GPU
  drops out partway through a range. It also uses the CPU when
  the only "GPU" is a software renderer (common in virtual machines and remote desktops), which
  would be many times slower.
- **GPU** fails rather than falling back.
- **CPU** always uses the CPU.

*Options → AI models* shows which GPU was found, and the Logs tab shows which device each run
used.

## Troubleshooting

- **"The AI helper (weebshot-infer) is missing"**: the models run in a separate helper program
  that ships with packaged builds. When building from source, see `CONTRIBUTING.md`. On a Mac it
  needs macOS 13.4 or later; the rest of weebshot runs on macOS 12.
- **Install failed**: check the Logs tab. If the download was interrupted, click **Install**
  again. A damaged install shows **Incomplete** and can be reinstalled the same way.
- **The cutout is patchy or flickers**: the model looks at each frame on its own. It does best
  with a clear subject against a distinct background, like most anime. Grainy, low-contrast or
  black-and-white footage, and close-ups where the subject fills the frame, can make it drop
  parts of the subject or change its mind from frame to frame. Check with **Preview** first.
- **A transparent WebM shows a black background**: the player doesn't support VP9
  transparency (Safari and QuickTime, for example). Browsers like Chrome and Firefox, Discord on
  desktop and most video editors show it transparent. For Apple apps, use APNG or PNG frames.
- **Slow**: check the Logs tab for "Running model (CPU)". If your GPU should work, update its
  driver.
