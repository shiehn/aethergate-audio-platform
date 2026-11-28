![Aethergate](docs/images/audio-platform.png)

# Aethergate

**The audio device layer, plus meters other processes can read.**

Aethergate is the component that connects an engine to real audio hardware (and to a fake device for tests), and is
part of **Signals & Sorcery**, an ecosystem of Rust audio components for building high-performance audio applications
and DAWs.

**Status: Planned: no code yet. This repository holds the design.**

**Documentation:** [signalsandsorcery.com/components/aethergate-audio-platform](https://signalsandsorcery.com/components/aethergate-audio-platform/) · [all twelve components](https://signalsandsorcery.com/components/) · [for agents](https://signalsandsorcery.com/#for-agents) · [llms.txt](https://signalsandsorcery.com/llms.txt)

## What it does

An engine needs a callback that runs once per hardware block, with input and output buffers and an accurate idea of
when that block will be heard. Aethergate gives every component above it one trait for that, with several backends
behind it:

- **A cpal backend**, the default on every platform, built on the cpal crate.
- **A CoreAudio backend** for macOS, optional, for when an application wants direct control of the hardware layer:
  realtime thread policy, paired input and output devices, and the device's own timing.
- **A fake device** that runs the callback from a plain thread or step by step from a test, with no hardware.
- **No device at all**, for offline render: the engine drives the callback itself as fast as it can.

It also holds **shared-memory meters**. An engine whose user interface runs in another process (a web view, an
Electron shell, a Python notebook) needs levels at display rate without a round trip per frame. Aethergate's meter
layout is a block of shared memory described by a descriptor (which meter groups exist and how big they are), written
by the audio side with a sequence lock and read by any process that maps it. Ballistics (peak hold, decay) are part of
the layout's contract, so every reader shows the same thing. A small C header lets non-Rust readers join in.

## How it will be used

```rust
// Illustrative sketch: planned, not final.
use aethergate::{AudioDevice, CpalBackend, DeviceConfig, IoCallback, IoTime};

struct Player { /* your engine */ }

impl IoCallback for Player {
    // Called on the device's realtime thread: no allocation, no lock, no blocking.
    fn process(&mut self, input: &[&[f32]], output: &mut [&mut [f32]], time: &IoTime) {
        self.render(output, time.sample_position);
    }
}

let mut device = CpalBackend::default_output()?;
let running = device.open(&DeviceConfig { sample_rate: 48_000, block: 256, ..Default::default() },
                          Box::new(Player::new()))?;
// Dropping `running` stops the device.
```

Swap `CpalBackend` for `FakeDevice` in a test and the same engine runs with no sound card, block by block, under
your control.

Meters, from the reading side:

```rust
// Illustrative sketch: planned.
let meters = aethergate::meters::Reader::open(&shared_name, &expected_layout)?;
let level = meters.group("tracks").get(3)?;   // peak and RMS, already with ballistics
```

## Design principles

- **One callback contract.** Every backend calls the same trait with the same timing information, so an engine never
  knows which backend it is on.
- **Realtime safety.** Backends set thread priority and floating-point modes from
  [Runecraft](https://github.com/shiehn/runecraft-audio-core) before calling you, and never allocate on your behalf.
- **Testable without hardware.** The fake device is a first-class backend, not a mock.
- **Versioned layouts.** The meter layout has a version and a descriptor hash. A reader refuses a layout it doesn't
  understand instead of showing wrong levels.
- **No global state.** Devices and meter blocks are values you open and drop.
- **Headless.** Nothing here draws. Meters are data for a user interface, wherever it runs.
- **Platforms.** macOS, Windows and Linux through cpal, with the optional CoreAudio backend on macOS. Web Audio as a
  backend (an audio worklet calling the same trait) is a later exploration.

## How it fits

Aethergate is in the "sound and devices" row of Signals & Sorcery. It depends on
[Runecraft](https://github.com/shiehn/runecraft-audio-core) for the realtime floor and on cpal (behind a feature).
Above it, [Leyline](https://github.com/shiehn/leyline-audio-graph) runs its graph inside Aethergate's callback, and
[Grimoire](https://github.com/shiehn/grimoire-daw-engine) chooses and configures the device. User interfaces, including
[Glyphwork](https://github.com/shiehn/glyphwork-audio-ui)'s meter widgets, read the shared-memory meters.

What Aethergate deliberately doesn't do:

- **No processing.** It moves buffers; the graph fills them.
- **No replacing cpal.** cpal stays the portable backend. Aethergate is a thin, testable layer around it with one
  optional native backend.
- **No MIDI hardware.** That is a job for crates such as midir.
- **No file I/O.** Reading and writing audio files belongs to
  [Scriptorium](https://github.com/shiehn/scriptorium-audio-media).

## The Signals & Sorcery components

Signals & Sorcery is an ecosystem of twelve Rust audio components ([signalsandsorcery.com](https://signalsandsorcery.com)). Each one is useful on its own, and together they
make a complete engine for audio applications and DAWs. Components meet at small published interfaces (traits, plain
data types, a wire protocol and documented file formats), never at each other's internals, so any one of them can be
replaced by another crate or by your own code.

| Component | Repository | Role | Status |
|---|---|---|---|
| [Runecraft](https://signalsandsorcery.com/components/runecraft-audio-core/) | [runecraft-audio-core](https://github.com/shiehn/runecraft-audio-core) | Shared contracts, realtime safety, process isolation and realtime-safe logging: the floor every other component stands on | Available (0.2, macOS) |
| [Orrery](https://signalsandsorcery.com/components/orrery-musical-time/) | [orrery-musical-time](https://github.com/shiehn/orrery-musical-time) | Tempo and meter, transports, bar, beat and sample maths, timed MIDI | Available (0.2, macOS) |
| [Summoner](https://signalsandsorcery.com/components/summoner-plugin-host/) | [summoner-plugin-host](https://github.com/shiehn/summoner-plugin-host) | Out-of-process VST3 and Audio Unit plugin hosting with crash isolation | Available (0.2, macOS) |
| [Aethergate](https://signalsandsorcery.com/components/aethergate-audio-platform/) | [aethergate-audio-platform](https://github.com/shiehn/aethergate-audio-platform) | Audio devices (cpal, CoreAudio, a fake device for tests) and shared-memory meters | Planned |
| [Leyline](https://signalsandsorcery.com/components/leyline-audio-graph/) | [leyline-audio-graph](https://github.com/shiehn/leyline-audio-graph) | A realtime audio graph with delay compensation, and a compiler from an edit model to a graph | Planned |
| [Cantrips](https://signalsandsorcery.com/components/cantrips-audio-dsp/) | [cantrips-audio-dsp](https://github.com/shiehn/cantrips-audio-dsp) | Built-in mixer DSP: sampler, fader, pan, meters, compressor | Planned |
| [Scriptorium](https://signalsandsorcery.com/components/scriptorium-audio-media/) | [scriptorium-audio-media](https://github.com/shiehn/scriptorium-audio-media) | Decode and encode, a sample store, streaming voices, crash-safe recording | Planned |
| [Tapestry](https://signalsandsorcery.com/components/tapestry-session-model/) | [tapestry-session-model](https://github.com/shiehn/tapestry-session-model) | Tracks, clips, lanes and scenes; edits with undo; a crash-safe project store | Planned |
| [Procession](https://signalsandsorcery.com/components/procession-timeline-engine/) | [procession-timeline-engine](https://github.com/shiehn/procession-timeline-engine) | What plays in each block: regions, notes, automation, launches | Planned |
| [Grimoire](https://signalsandsorcery.com/components/grimoire-daw-engine/) | [grimoire-daw-engine](https://github.com/shiehn/grimoire-daw-engine) | The assembled engine and its headless JSON-RPC protocol | Planned |
| [Familiar](https://signalsandsorcery.com/components/familiar-plugin-sdk/) | [familiar-plugin-sdk](https://github.com/shiehn/familiar-plugin-sdk) | An SDK for plugins and panels that extend a Signals & Sorcery engine | Planned |
| [Glyphwork](https://signalsandsorcery.com/components/glyphwork-audio-ui/) | [glyphwork-audio-ui](https://github.com/shiehn/glyphwork-audio-ui) | Audio UI widgets: meters, knobs, faders, waveforms | Planned |

Dependencies point down, never up. A component may depend on components in the rows below it, never on one above
it, and most need far less than everything below them.

```text
Extend and display   Familiar, Glyphwork
The engine           Grimoire
Musical structure    Tapestry, Procession
Signal flow          Leyline
Sound and devices    Cantrips, Scriptorium, Aethergate, Summoner
The floor            Runecraft, Orrery
```

## Licence

MIT. See [LICENSE](LICENSE).
