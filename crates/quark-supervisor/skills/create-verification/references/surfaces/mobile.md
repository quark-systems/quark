# Mobile app

**Launch and isolate.** A fresh simulator or emulator for each run, created by the run, named after it, and deleted in cleanup. Never use a device a person has open.

- iOS: `xcrun simctl create`, `boot`, `install`, `launch`, and `delete` at the end. Needs macOS with Xcode.
- Android: an emulator from a virtual device made for the run, on its own port, and `adb -s <serial>` in every command so that nothing reaches another device. Needs hardware virtualization.

Where the machine has neither, the driver says which prerequisite is missing and the features are reported as not tried. A web preview of the app is not the app.

**Doctor.** The device is booted and is this run's, the app's version is this build's, and its first screen shows.

**Drive.** Flows with the tool the repo has. Without one, Maestro is the least to set up and reads as a person's steps; Appium reaches more. Find things by accessibility id or visible text, not by coordinates.

**Evidence.** A screenshot after each step, a screen recording of the flow (`xcrun simctl io <device> recordVideo`, `adb shell screenrecord`), and the device's log for the app only.

**Traps.** First-run permission prompts: grant them in the setup, and cover the prompt itself as a feature of its own. Rotation, dark mode, large text and no network are cheap to try and often broken.
