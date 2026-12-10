# Vendored design system

This folder is a copy of the **Quark Systems** design system, kept on claude.ai as an artifact
(https://claude.ai/artifact/CCCB1PNGr71mC6E2gWn77t). The artifact is the source of truth; do
not edit these files here. Change the artifact, then copy its `project/` files over this folder.

- Copied from artifact version `1796863493-5294` on 2026-12-10.
- Start with [README.md](README.md), the brand book. It also maps the design system's token
  names to the app's CSS variables in `app/src/styles.css`.
- `tokens.json` holds every token; `tokens.css` is generated from it.
- `components/bundle.js` and `bundle.css` are a reference implementation for mocks
  (`window.QS`, React 18). The app's real parts are in `app/src/ui`.
- Pictures (logos, harness marks, app and web icons) live in the artifact's asset store and are
  not copied here. The SVG marks are in [docs/brand](../brand/).
- Left out: the artifact's index (`design-system.json`), which only names its uploads.
