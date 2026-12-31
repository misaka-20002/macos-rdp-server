# Parts of macrdp

What is here and what it is for: see `README.md`. `server/` compiles it, so its tests run there:
`cd ../server && cargo test --locked --workspace`.

- The version of the camera and of the microphone comes from a checksum of their sources (see the two `build.sh`). Changing
  even a comment there makes macOS replace the driver, which can need a restart.
- Trouble with keys, clicks or the unlocking of the desktop: ask the user what they saw. The log often says only that it
  failed; "the field shook" or "one dot short" is what found the causes.
- What happens when a client connects or leaves has to be tested by really disconnecting and connecting again.
- Before changing the camera, read `docs/camera-extension-setup.md`; before changing the reader of the login cards or its
  script, `docs/smart-card-redirection.md`.
- `docs/ironrdp-divergences.md` lists this project's and macrdp's changes to IronRDP. Read it before changing an IronRDP
  crate, and keep it up to date.
- `docs` and some comments still name files and options of macrdp's own server, which isn't here any more.

@docs/macos-gotchas.md

@docs/known-quirks.md

@docs/conventions.md
