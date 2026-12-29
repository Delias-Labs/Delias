Before you change anything here, read [CONTRIBUTING.md](CONTRIBUTING.md) and follow it.

Never run a command of a development build, `cargo run` included, under the user's own `HOME`: it can open their real memory in `~/.delias` and point their agents at your build. `cargo test` is safe, and CONTRIBUTING.md names the script that tries a change by hand.
