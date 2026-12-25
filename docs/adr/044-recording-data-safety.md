# ADR 044: Data Safety During A Recording

- **Status:** Accepted
- **Date:** 2026-12-25
- **Extends:** [ADR 030](./030-recording-completeness-accounting.md)

## Context

ADR 030 made stalls visible and kept the USB transfers running through a short
pause of the drive. Tests that stopped drives, killed the program, and loaded the
computer still found ways to lose events:

- 16 MiB between reader and drive bridge 84 ms at 200 MB/s. Consumer drives pause
  for longer.
- Up to several megabytes stayed in the memory of the program, and everything
  since the last flush of the operating system would be gone after a power cut.
- With 16 busy processes on 8 cores the reader thread ran up to 46 ms late. The
  queued USB transfers covered 10 ms.
- Refused settings, a preview that could not decode, or a computer that went to
  sleep ended the recording.
- A crashed reader thread left the application showing a running recording.
- The event count came from the preview, which may skip packets.

## Decision

1. **Buffers follow measured pauses.** 128 MiB between reader and drive, allocated
   only when needed, and 64 USB transfers of 64 KiB.
2. **The reader runs before other work** while recording: the real-time class on
   macOS, a raised priority on Windows and Linux. On macOS the libusb thread that
   receives the transfers is raised as well, on Windows and Linux the thread that
   writes the file and the one that reads a camera of a plugin.
3. **Data leaves the program every second** and is sent to the drive every 5 s from
   a separate thread, so the writer never waits for the confirmation. After a
   recording the whole file is confirmed.
4. **The writer counts the events** of what it wrote.
5. **Only what threatens the file ends a recording.** Refused settings and a failed
   preview are warnings. Everything that ends a recording says what is in the
   file. A crash of a thread is reported like any other error.
6. **The sidecar says how the recording ended.** It is written at the start with
   `finished = false` and replaced as a whole at the end. It also lists settings
   that changed during the recording.
7. **A file that breaks off opens** up to its last whole event.
8. **The computer stays awake** while recording, and the application asks before
   it closes.

## Alternatives

- **Synchronous writing (`O_SYNC`) or a confirmation after each write.** Nothing
  would be lost after a power cut, but the writer would wait for the drive all
  the time, which is the cause of gaps.
- **More USB transfers instead of a raised priority.** The delays under load have no
  fixed limit, and Linux grants all USB devices together 16 MiB.
- **Unlimited memory.** A drive that is too slow for the camera would end in a crash
  of the program instead of a message.

## Consequences

- With the same load the reader is at most 0.5 ms late. Recordings of 3 GB at
  200 MB/s and at 400 MB/s matched byte for byte.
- After a crash of the program at most the last second is missing, after a power
  cut the last seconds.
- Memory use can grow by 128 MiB while a drive falls behind.
- Linux only grants the raised priority to users with a `nice` limit. Without it a loaded computer can still cause
  gaps there. Asking the desktop service `rtkit` would avoid the manual step and is left for later.
- Transfers and priority were tested without a camera, because none was available.
  The next test with an EVK4 has to cover them.

See [Recording Completeness](../features/recording-completeness.md).
