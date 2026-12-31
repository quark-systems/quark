# Quark documentation

Start with the [README](../README.md) for what Quark is and how to install it, and the [CHANGELOG](../CHANGELOG.md) for what each release changed.
Each section below is a folder; add new pages to the folder they belong in and list them here and in that folder's index.

## Getting started

- [Install](../README.md#install): the Mac app (Apple silicon) and the Setup page that checks this Mac.
- [Build from source](getting-started/build-from-source.md): prerequisites, `quarkd doctor`, building and running quarkd and the app, your first Project, where data lives, upgrading `~/.quark`.
- [External tools](getting-started/external-tools.md): every program Quark runs (tmux, gh, bd and Dolt, and treehouse as an optional fallback), what for, and how to install it.
- [Releasing](development/releasing.md): cutting a release, the Mac build, signing, and the Windows build (off for now).
- [Self-hosting](../selfhost/README.md): run Quark's own development as a Quark Project, and set up any Project from a directory.

## Concepts

- [Concepts](concepts/README.md): Projects, the coordinator, workers, decisions, verification gates, memory and dispatch, and the names behind them.

## API

The daemon's `/v1` HTTP API and event stream. The [OpenAPI document](../api/openapi.json) is the contract.

- [API overview](api/README.md): conventions, the event stream, regenerating the OpenAPI document.
- [Projects](api/projects.md): creating and provisioning Projects.
- [Decisions](api/decisions.md): questions and holds that wait on a person.
- [Pull requests](api/pull-requests.md): the PR center, gate evidence, comments and merges.
- [Terminals](api/terminals.md): coordinator and worker terminals.
- [Memory](api/memory.md): proposals, Project memory and user-level memory.
- [Dispatch](api/dispatch.md): reading, saving and testing dispatch rules.
- [Imports](api/imports.md): seeding Quark from a firstmate home.
- [Desktop app contract](../app/CONTRACT.md): every endpoint the app calls and the shape it expects.

## Configuration

- [Verification gates](configuration/verification-gates.md): checks, journeys and holdout tests in `project.yaml`.
- [Dispatch rules](configuration/dispatch-rules.md): `dispatch.yaml`, the classifier and `~/.quark/config.yaml`.
- [Importing from firstmate](configuration/firstmate-import.md): what an existing firstmate home becomes in Quark.
- [Agent sidecar](configuration/agent-sidecar.md): a deployment's own daemon beside the agents in every Quark Cluster actor.

## Engine internals

How quarkd's native engine works inside. See the [engine index](engine/README.md).

## Development

- [Contributing](../CONTRIBUTING.md): the pull request flow, DCO sign-off, and the rules every change follows.
- [Working on Quark](development/README.md): repository layout, crates, tests, CI and agent skills.
- [Desktop app](../app/README.md): screens, keys, running and testing the app.
- [App glossary](../app/GLOSSARY.md): the words the app uses.
- [Design system](design-system/README.md): the Quark Systems brand book, tokens and reference components, vendored from the design system artifact ([how](design-system/VENDORED.md)).
- [Brand marks](brand/README.md): the cell marks, lockups and app icons.
