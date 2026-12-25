# Troubleshooting

When you report a problem, please include the AugurRS version (`Help` menu) and the end of the
[session log](./features/session-log-and-crash-visibility.md). `View ▸ Statistics`, under *For developers*, copies its
path with **Copy log path**.

## Installing and Starting

| Problem | What to do |
|---|---|
| macOS or Windows blocks the first start | The downloads are not notarized or signed. [Installing](./releases.md#installing) describes the one-time approval |
| The window stays empty, or AugurRS closes at the start | Start it with the other renderer: `AUGUR_RENDERER=glow AugurRS`, or in the Windows PowerShell `$env:AUGUR_RENDERER="glow"; .\AugurRS.exe` |
| On Linux no file dialog opens | Install a [file dialog](./getting-started.md#linux-file-dialogs) for your desktop |
| AugurRS closed by itself | Look for `PANIC` or `CRASH` in the session log. [Session Log](./features/session-log-and-crash-visibility.md#why-crash-is-found-late) explains the difference |

## Camera

| Problem | What to do |
|---|---|
| `No camera found`, `no Treuzell-compatible EVK device found` | Connect the EVK4 directly over USB 3.0. On Windows, install the [driver](./getting-started.md#windows-camera-driver); on Linux, set the [permissions](./getting-started.md#linux-permissions) |
| The camera is found but does not open | Close other programs that use it, such as Metavision Studio, then replug it |
| Another camera is not listed | It needs a plugin, see [Other Event Cameras](./getting-started.md#other-event-cameras-beta) |
| `external triggers cannot be toggled while streaming` | Stop the preview, change the setting, start again |
| `The camera refused the new settings` | The sensor keeps its previous settings, and a recording goes on. Try smaller steps, or undo the last change |
| The trigger counter stays at zero | Check wiring and signal level. [External Triggers](./features/external-triggers.md) explains the counter |
| Changed settings have no effect | Click `Apply Settings`. While `Lock settings while recording` is on, this is not possible during a recording |

## Image

| Problem | What to do |
|---|---|
| The image is black or very dark | Move something in front of the camera: without change there are no events. Then set `Contrast` to `Auto` or raise `Settings ▸ Acquisition time` |
| The image is noisy | Try the **Digital Filters** or raise `diff_on` and `diff_off`. Single bright pixels belong into the [pixel mask](./gui.md#pixel-mask) |
| Only part of the sensor is visible | Reset the ROI in the left panel and switch off `Crop to ROI` |
| Lengths are marked `(uncal.)` | Enter and confirm the [pixel scale](./features/pixel-scale-calibration.md) |
| The preview stutters | Lower `Settings ▸ Advanced` update rates, the 3D `Points` maximum, or `History`. Recordings are not affected |

## Recording

| Problem | What to do |
|---|---|
| The line below the preview says **Possible gaps** | The disk was too slow or the camera driver lost data. Record to a fast internal disk, reduce the ROI, or raise the thresholds. On Linux, let AugurRS [run before other programs](./getting-started.md#linux-recording-while-the-computer-is-busy). See [Recording Completeness](./features/recording-completeness.md) |
| The drive is nearly full | AugurRS says so when less than 10 minutes or 2 GB are left. Free space, or stop and record to another drive |
| `the drive is full` | The recording has ended. Everything up to this point is in the file |
| `The drive could not store a part of the recording` | The drive reports an error, for example because it is failing or was unplugged. Stop, copy the file, and use another drive |
| `stopped because of a bug in the program` | The recording has ended, and everything up to this point is in the file. Please report it with the session log |
| `This recording was not closed properly` | AugurRS or the computer stopped during the recording. The file is good up to its last seconds, see [Recording Completeness](./features/recording-completeness.md#what-is-in-the-file-when-something-goes-wrong) |
| The file has another name than I entered | A file with that name existed, so AugurRS added the time |
| Trigger edges are missing | `.es` and `.dat` cannot store them. Only `.raw` recordings contain triggers |

## Files and Configuration

| Problem | What to do |
|---|---|
| `.h5` files do not open | Releases do not include HDF5. Build it yourself, see [HDF5 File Support](./features/hdf5-file-support.md) |
| A `.dat`, `.es`, or `.aedat4` file is rejected as too large | These formats are limited to 256 MiB for now |
| `.csv` files do not open | They need a `%geometry:W,H` line, see [Decoded File Formats](./features/raw-replay.md#decoded-file-formats) |
| `missing field` when loading a TOML file | The file lacks a [required section](./configuration.md) |
| `exceeds sensor bounds` | The ROI does not fit on the sensor. If the size in the message is not that of your camera, correct `sensor_width` and `sensor_height` in [`[global]`](./configuration.md#global) |

## Plugins

| Problem | What to do |
|---|---|
| A plugin shows a load error | `Plugins ▸ Plugin Manager…` shows the reason. Plugins built for AugurRS 2 must be rebuilt or updated |
| **Add Plugins…** is disabled | Downloads are switched off with `AUGUR_NO_UPDATE_CHECK`, or the build does not include them |
| An update cannot be installed | Stop the preview, recording, replay, or analysis first |
| Live results have gaps | Live output shows only the frames the computer keeps up with. Use an [analysis run](./features/analysis-runs.md) for complete results |
