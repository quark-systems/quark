# Recipes by surface

One file for each kind of thing a person can use. Read the one that fits the surface you are writing a driver for; it says how to launch and isolate it, how to drive it, and what counts as evidence.

- [Web app](web.md)
- [Desktop app](desktop.md)
- [Mobile app](mobile.md)
- [CLI or TUI](cli.md)
- [Backend service](service.md)
- [Service on Kubernetes](kubernetes.md)
- [Data pipeline](data-pipeline.md)
- [ML pipeline](ml-pipeline.md)

A repo with several surfaces gets one driver for each, such as `verify-shop-web` and `verify-shop-api`. Do not write one driver that does everything: each is launched, checked and cleaned up by itself.

These are starting points, not templates. What the repo already uses wins, and every command in the driver you write must have been run once in this repo. Check a tool's current documentation before you rely on a flag named here.

Two rules hold for every surface:

- **Nothing shared is changed.** No production system, no shared staging data, no instance someone else started. When only a shared system exists, the driver says so and stays read-only there.
- **Credentials are named, never written.** The driver lists the environment variables it needs and its doctor says which are missing. It never prints their values, and no evidence holds one.
