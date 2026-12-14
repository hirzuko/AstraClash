# AstraClash · Beta

[<kbd>　Русская версия　</kbd>](README.ru.md)

AstraClash is a native Windows x64 client built with Rust and Slint. It supports TUN and system proxy modes, subscription imports, server selection, and separate routing rules for each profile.

**This project is in beta. Updates will be infrequent and may stop entirely.** The builds are unsigned and have not undergone a security audit. English is the default language. Switch to Russian under **Settings → Look & sound → Language**.

## Getting started

1. Download the installer from [Releases](https://github.com/hirzuko/AstraClash/releases) or extract the portable ZIP to a writable folder.
2. Run `astraclash.exe`. Open **Profiles** and add a subscription URL or a server link.
3. Choose a server. To use TUN, install the Windows service under **Settings → Connection**. Windows will ask for administrator approval. Disconnect any other VPN before connecting.

Use the **⋯** menu on a profile card to edit its routing rules. Closing the window leaves AstraClash running in the system tray. To disconnect and quit, right-click the tray icon and select **Exit AstraClash**.

The portable build stores data next to the executable. Encrypted profiles are tied to your Windows account. Deleting the portable folder leaves the TUN service and any startup tasks in place. Disable those options in Settings before removing the folder.

## Building from source

Install Rust with edition 2024 support, MSVC, and the Windows SDK. From the repository root, run

```powershell
cargo build --locked --release --workspace
```

To build the installer and portable ZIP, extract the [v1.19.35 core archive](https://github.com/MetaCubeX/mihomo/releases/download/v1.19.35/mihomo-windows-amd64-v1-v1.19.35.zip) into `target/core`, then run `./packaging/package.ps1` in PowerShell. This rebuilds the release with local build paths remapped and writes both packages to `target/sanitized`.

## License

AstraClash is licensed under [GPL-3.0-only](LICENSE). The release packages include the unmodified [MetaCubeX/mihomo v1.19.35 core](https://github.com/MetaCubeX/mihomo/tree/v1.19.35). [Download the core source code](https://github.com/MetaCubeX/mihomo/archive/refs/tags/v1.19.35.zip).
