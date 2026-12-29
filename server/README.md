# The server for several people (trial)

The first stage of [the design](../docs/main-service-design.zh.md): it only shows whether a client can change between a
page and a desktop without connecting again. Picture, keyboard, mouse and touch screen, one client, one person. The server to use is
still `../macrdp-kerberos`.

| Folder | What it is |
| --- | --- |
| `connection` | Has the clients' connections and speaks RDP. Shows a page of its own, or a desktop |
| `agent` | One in each login session: the desktop as H.264, keyboard and mouse. Doesn't speak RDP. Keyboard, mouse and touch are macrdp's code, shared by path and by two links in `agent/src` |
| `link` | What they say to each other |

`cargo test` runs on Linux too. On a Mac with the other server set up, `./trial.sh build` and `./trial.sh start --cycle 20`
serve port 3392. When the client leaves, the desktop is locked.
