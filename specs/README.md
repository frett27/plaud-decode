# Plaud Decode specs

This folder is the functional specification of Plaud Decode. It consolidates the current product behavior so later work can improve the system by function modeling: each capability is a named function with inputs, outputs, rules, and composition.

| Document | Role |
| --- | --- |
| [function-model.md](function-model.md) | Human-readable function model: context, data, catalog, composition, surfaces, invariants |
| [functions.json](functions.json) | Machine-readable catalog of the same functions |

## How to use this for function modeling

1. Start from a user outcome, for example “archive a call and get a resume”.
2. Find the composing functions in the catalog.
3. Check inputs, outputs, and invariants before changing behavior.
4. Update the catalog, the JSON, and the implementation together.

Function IDs are stable. Add a new ID when a new capability appears. Do not reuse an ID for a different meaning.

## Layers

| Layer | Prefix | Meaning |
| --- | --- | --- |
| Device | `F-DEV` | Discover, read, and clear archived files from a USB Plaud Note volume |
| Audio | `F-AUD` | Inspect, decode, wrap, and play `.ASR` / Ogg audio |
| Archive | `F-ARC` | Persist recordings, catalog, and memos |
| Speech | `F-SPH` | Local transcription, speakers, and resume |
| Preferences | `F-PREF` | Interface language, local data, archive, and transcription folders |
| Surface | `F-CLI` / `F-GUI` | CLI and desktop entry points |
| Library | `F-LIB` | Public crate API used by the surfaces |

## Status

The catalog describes the software as implemented now. Gaps that are useful for the next modeling pass are listed at the end of [function-model.md](function-model.md).
