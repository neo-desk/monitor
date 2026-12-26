# System Monitor

Processes with filter, sort, thread counts and End process (with confirmation); each one's CPU is of one core, as Activity Monitor and `top` give it, so a process busy on two cores reads 200%. Open a process to see its memory, its swap and a live table of its threads with each one's CPU use. Per-core CPU, memory, swap and network history; disk usage. A Network page shows what is coming and going and how much in all, each interface with its addresses and its own rates, and, on macOS, which programs are sending and receiving. A Sensors page shows temperatures for the CPU, GPU, memory and storage where the hardware reports them, with fan speeds. On Windows, which has no sensors to ask, they are HWiNFO's, while it runs with Shared Memory Support on. An Energy column shows the power each process has drawn since the last sample: on macOS from the kernel's own count for each process (your own processes; the system's need permission), on Linux an estimate that shares the processor's measured power by processor time, where the system lets it be read. Memory pressure, coloured green, yellow or red as Activity Monitor has it, is in the sidebar and graphed on the Resources page: from the kernel's own figures on macOS, and from pressure stall information on Linux. On macOS a process's memory is its physical footprint, the figure Activity Monitor shows, which counts compressed and swapped-out memory as well as what is in RAM. **Ask Apollo** finds out about the selected process and puts it to Neo's assistant: where its program is and whose it is (macOS, an app, Homebrew, your own), who signed it, what started it and whether it would be started again, the files it has open, and, watched for a second, which libraries its processor time went to and what that work is. Apollo answers from those facts and shows them under its answer. Shift with the arrow keys selects several, which are described and asked about together. In a small window, a tile beside others say, the sidebar becomes a rail of icons and the process table keeps the columns it has room for, down to 320 by 280.

Part of [Neo](https://github.com/neo-desk/toolkit), whose toolkit and shared parts it takes at the revision named in `Cargo.toml`.

```sh
cargo run                         # run it from here
cargo xtask install               # build it and add it to this computer's app launcher, following stable
cargo xtask install --from stable # or install the newest release (or --from nightly)
cargo xtask uninstall
cargo test
```

## Releases and updates

A tag `vX.Y.Z` matching the version in `Cargo.toml` releases that version on the **stable** channel; `main` is released every night it changes on the **nightly** channel, as the pre-release tagged `nightly` (`.github/workflows/release.yml`). An installed System Monitor looks at its channel when it starts, and installs anything newer to run from the next time it opens; while it runs, a notification says when something new is out. Its settings (⌘, or Ctrl+,) choose the channel, or Settings ▸ Updates does for every Neo app.
