# RWManager

Windows desktop file manager built with Rust and egui.

## Features

- Tabs, drive and quick-access navigation, address bar, and folder search.
- Details, list, and large-icon views with sorting, grouping, and configurable columns.
- Image thumbnails and file preview pane; Gregorian and Hijri date display.
- Copy, cut, paste, drag and drop, rename, new folder, and delete to Recycle Bin. Shift+Delete permanently deletes after confirmation.
- Windows shell icons, context menus, and file properties.

## Download

Download `rwmanager.exe` from [Releases](https://github.com/Hessam839/RWManager/releases). Runs on Windows; no installer required.

## Build

Requires Windows and a Rust toolchain. From repository root:

```sh
cargo build --release
```

Executable: `target/release/rwmanager.exe`.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+T` / `Ctrl+W` | Open / close tab |
| `Ctrl+F` | Search current folder |
| `Ctrl+P` | Toggle preview |
| `Alt+Left` / `Alt+Right` / `Alt+Up` | Back / forward / parent folder |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copy / cut / paste files |
| `F2` | Rename |
| `Ctrl+Shift+N` | New folder |
| `Delete` / `Shift+Delete` | Recycle / permanently delete |
| `F5` | Refresh |
