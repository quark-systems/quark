# Desktop app

**Launch and isolate.** Build the app and start it with its own profile: a separate user data directory, configuration directory and single-instance lock. An app that allows one instance only must not be driven while a person's copy runs; the doctor refuses.

**Pick the way in, best first.**

1. The app's own web build in a headless browser against its real backend, where its screens are web pages (Tauri, Electron and webview apps). Then use the [web](web.md) recipe. This does not reach menus, tray, windows, shortcuts or updates: list those as not covered.
2. The packaged app over its debug port or WebDriver. Electron opens a DevTools port with `--remote-debugging-port`. Tauri has a WebDriver server for some systems only; check which.
3. The accessibility interface of the system, for native apps: the Accessibility API on macOS, UI Automation on Windows, AT-SPI on Linux. The program that drives needs permission, which a person grants once: a prerequisite the driver names.

**Doctor.** The process is the one this run started, its build is this checkout's, and its first window shows what it should.

**Evidence.** Screenshots of the window, not of the whole screen, which may show a person's other work. The window's state (title, size, focus), the app's log, and the files it wrote in the private profile.

**Traps.** Never drive the person's own desktop session: use a virtual display or a virtual machine. A system permission dialog blocks everything behind it and must be named, not clicked away.
