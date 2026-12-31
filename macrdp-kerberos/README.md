# Parts of macrdp

The code, drivers and packaging scripts of [clintcan/macrdp](https://github.com/clintcan/macrdp) (`125e4fb`) that
[`server`](../server/README.md) uses, with this project's changes. They are no program of their own: `server` compiles them
by path and runs their tests, and `server/trial.sh` builds the drivers.

| Folder | What it is |
| --- | --- |
| `src` | Input, clipboard, sound, displays, printing, camera, passkeys, login cards and permissions on the Mac |
| `gui/Sources/macrdpcamera`, `packaging-kerberos/camera-extension` | The camera |
| `packaging-kerberos/microphone-driver` | The microphone and the speaker |
| `packaging-kerberos/passkey-provider` | Passkeys |
| `ifd-handler` | The reader of the login cards |
| `packaging` | Icons, disk image, notarization, and installing or removing the reader by hand |
| `vendor/macrdp-rdpeudp` | RDP over UDP |
| `docs` | What macrdp's authors found out about macOS, clients and IronRDP |

The version of the camera and of the microphone comes from their sources. Any change to those makes macOS replace the driver,
which can need a restart.

`docs` and some comments still name files and options of macrdp's own server, which isn't here any more. The first commit
has all of it.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
