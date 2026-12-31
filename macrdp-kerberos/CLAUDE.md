# Parts of macrdp

What is here and what it is for: see `README.md`. `server/` compiles it, so its tests run there:
`cd ../server && cargo test --locked --workspace`.

- The version of the camera and of the microphone comes from a checksum of their sources (see the two `build.sh`). Changing
  even a comment there makes macOS replace the driver, which can need a restart.
- `docs/ironrdp-divergences.md` lists this project's and macrdp's changes to IronRDP. Read it before changing an IronRDP
  crate, and keep it up to date.
- `docs` and some comments still name files and options of macrdp's own server, which isn't here any more.

@docs/macos-gotchas.md

@docs/known-quirks.md

@docs/conventions.md
