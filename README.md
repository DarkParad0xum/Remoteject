# Remoteject

[Deutsch](README.de.md)

All your remote connections in one window: RDP, SSH, VNC, web pages and file transfer, sorted in a tree with inherited credentials.
On your own with a database file, or as a team with the Remoteject server that you run yourself.

![Overview: on the left the tree with favorites and folders, on the right favorites, recently used connections and what is reachable](docs/screenshots/overview.png)

- **Connections:** RDP in a tab, in its own window or full screen, SSH in the built-in terminal or with PuTTY, VNC with a built-in
  viewer (also through an SSH tunnel), web pages with sign-in, and external programs.
- **File transfer:** SFTP, FTP and WebDAV with two panes, a queue and a built-in editor. The files of every SSH connection are one
  click away.
- **Inheritance:** credentials and settings are stored once at a folder and apply to everything below it.
- **Overview:** favorites, recently used, open sessions and which targets can be reached right now.
- **Import** from Remote Desktop Manager, .rdp files and Active Directory. RustDesk address books in the tree if you like.
- **Remote help:** the computers of your Active Directory in the tree with the signed-in user, a double-click offers Windows Remote
  Assistance.
- **SSH keys:** create, rename, save as a PuTTY file, edit `config` and known hosts.
- **Looks:** 8 light and 8 dark themes or like Windows, font and size to choose.
- **Seven languages:** English, German, French, Spanish, Italian, Portuguese and Dutch.
- **No graphics card needed.** This also works in virtual machines and over Remote Desktop.

## In a team

- **Remoteject server:** keeps the database in one place, in Docker or on Windows with its own manager. It cannot read the contents, they are
  only decrypted on the PCs. If it cannot be reached, the last copy opens read-only.
- **Roles:** administrator, editor and reader. Readers connect without seeing passwords.
- **Protected folders:** only selected accounts see them, their contents have a key of their own.
- **Personal area:** connections of your own that nobody else sees, not even administrators.
- **Second factor:** one-time codes or a key file, administrators can require both.
- **Change log:** who changed what and when, chained and signed, without passwords.

What these locks can do and where they end is described in [SECURITY.txt](SECURITY.txt).

| | |
| --- | --- |
| ![File transfer with queue](docs/screenshots/transfer.png) | ![Built-in SSH terminal](docs/screenshots/terminal.png) |
| File transfer: this PC on the left, the server on the right | SSH in the built-in terminal |
| ![Edit connection](docs/screenshots/connection.png) | ![Permissions of a folder](docs/screenshots/access.png) |
| Connection with inherited credentials or those of a group | Protected folder: who sees it and who can change it |
| ![Change log](docs/screenshots/audit.png) | ![SSH keys](docs/screenshots/sshkeys.png) |
| Change log with verification | SSH keys and the hosts that use them |
| ![Dark theme](docs/screenshots/dark.png) | ![User management](docs/screenshots/users.png) |
| Dark theme | User management |

The pictures show sample data.

## Getting started

You need 64-bit Windows 10 or 11 or a matching Windows Server. Download one of the packages from the
[Releases](https://github.com/DarkParad0xum/Remoteject/releases) page:

| Package | For |
| --- | --- |
| `Remoteject-<version>-windows-x64-portable.zip` | unpack it to any folder and start `Remoteject.exe` |
| `Remoteject-<version>-windows-x64-user.msi` | installs for your own user, no admin rights needed |
| `Remoteject-<version>-windows-x64-system.msi` | installs for all users, for software deployment |
| `Remoteject-Server-<version>-docker.zip` | the server for Docker |
| `Remoteject-Server-<version>-windows-x64-portable.zip` | the server for Windows, to try it out |
| `Remoteject-Server-<version>-windows-x64-user.msi` | the server for a single Windows user |
| `Remoteject-Server-<version>-windows-x64-system.msi` | the server as a Windows service |

The packages are not signed with a code signing certificate, so Windows may show a warning on the first start. The checksums
are listed in `SHA256SUMS.txt` with every release.

How everything works is described in [MANUAL.txt](MANUAL.txt).

## The server

You only need it if several people or PCs share a database. It runs in Docker or on Windows.

### Docker

1. Unpack `Remoteject-Server-<version>-docker.zip`.
2. In `docker-compose.yml`, set `REMOTEJECT_HOSTNAME` to the name the PCs use to reach the server.
3. `docker compose up -d --build`
4. `docker logs remoteject-server` shows the setup code and the fingerprint of the certificate.

### Windows

The server runs as a Windows service, for a single user or straight from a folder. All three packages come with the **Remoteject
Server Manager**, so there is no need to edit configuration files.

| | |
| --- | --- |
| ![Overview of the server manager](docs/screenshots/server.png) | ![Databases page of the server manager](docs/screenshots/server-databases.png) |
| Overview: state, fingerprint and setup code | Every setting with its default and an explanation |

- **Start, stop and restart** with one click, the state is always shown at the top.
- **All settings** for network, certificate and databases. It points out wrong values before saving.
- **Fingerprint and setup code** to compare and copy, you need both when you move your database.
- **Log** on a page of its own, startup and errors separate from sign-ins and changes.
- **Icon in the notification area** if you like: it tells whether the server is running and starts and stops it.

1. Install `Remoteject-Server-<version>-windows-x64-system.msi`, the service starts by itself.
2. Open *Remoteject Server Manager* in the Start menu and copy the setup code.

### Moving your database

Open your database in Remoteject and choose *File > Move to server ...*, the address is `https://<name of the server>:8444`. Accounts, permissions and the change log come
along. Everything else, such as reverse proxies, updates and backups, is in [MANUAL-SERVER.txt](MANUAL-SERVER.txt).

## Updates

Remoteject checks the releases here on GitHub when it starts, you can turn that off in the settings. Every update is signed, and
the signature is checked before anything is replaced. If your database is on a Remoteject server, the new version comes from
there, so update the server first. An installation with the system.msi only shows new versions.

Remoteject sends nothing home. It connects to the targets you set up, to your server and to GitHub for updates.

## Building

You need Rust (stable, `x86_64-pc-windows-msvc`) and the Visual Studio Build Tools:

    cargo build --release                       # target\release\Remoteject.exe
    cargo build --release -p remoteject-server  # the server
    cargo test --workspace

`make-release.ps1` builds the packages. The comments in the source code are in German.

## License

[MIT](LICENSE). The licenses of the libraries that are built in are in [assets/LICENSES.txt](assets/LICENSES.txt) and
[server/LICENSES.txt](server/LICENSES.txt). The built-in VNC viewer is [noVNC](https://github.com/novnc/noVNC) (MPL 2.0),
unmodified in `vendor/novnc`.
