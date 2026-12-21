# systemd units

`loomd.socket` listens on the default socket and hands loomd the descriptor, so loomd starts on the
first connection.

Install them as user units:

```sh
mkdir -p ~/.config/systemd/user
cp systemd/loomd.socket systemd/loomd.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now loomd.socket
```

## Stopping loomd

Stop the socket unit as well as the service. Every open Claude session reconnects to the socket by
itself, and a connection to it starts `loomd.service` again:

```sh
systemctl --user stop loomd.socket loomd.service
```

`systemctl --user start loomd.socket` brings it back. To keep it off after the next login too,
disable the socket: `systemctl --user disable loomd.socket`.

## The service's environment

`loomd.service` runs `~/.cargo/bin/loomd`; change `ExecStart` if the binary lives elsewhere. It
gets the user manager's environment, not the shell's, so a `LOOM_VAULT` or `LOOM_DB` from
`loom init` doesn't reach it. Set them with `systemctl --user edit loomd.service`, as
`Environment=` lines under `[Service]`. A shell whose `LOOM_SOCKET` points anywhere but the default
socket bypasses the unit.
