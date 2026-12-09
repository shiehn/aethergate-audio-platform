# Changelog

## Unreleased

- While a Mac device plays, its inputs are switched off.
- Input on macOS: opened only when the user has allowed the microphone, with the device's own count of lost frames, its capture
  time and its clock domain. `Counters::input_silent_frames` shows when no sound is arriving.
- `Stream::pause` and `Stream::resume`, for backends that can stop the device between sounds.
- `Host::current`: a device's rate, period and channels, without opening it.
- `LatencyReport` has `output_safety_frames`, and `output_device_frames` no longer includes the safety offset.
- `aethergate` depends on `runecraft-core` alone, the part of Runecraft that needs no operating system.
- `aethergate-coreaudio` loads CoreAudio the first time a device is asked for.

## 0.1.0

- `aethergate`: the portable device interface, the shared callback runner, the simulated and offline devices, and the contract checks.
- `aethergate-coreaudio`: output streams on macOS.
