# my-devdocs

A terminal UI for browsing [DevDocs](https://devdocs.io) documentation offline.

![Rust](https://img.shields.io/badge/rust-stable-orange)

![screenshot](./screenshot.png)

## Features

- Browse 400+ documentation sets from DevDocs in your terminal
- Full-text search across all installed docs (powered by SQLite FTS5)
- Scope search to a specific docset by typing `docname:`
- Three-panel layout: Docsets / TOC / Content
- Collapsible TOC groups by type
- Code block highlighting and markdown-style rendering
- Mouse support
- Keyboard-driven navigation with vim-style keybindings (`j`/`k` to scroll)
- Local SQLite database for fast indexing
- Works offline after initial download

## Installation

```sh
cargo install --path .
```

Or build from source:

```sh
git clone https://github.com/cch123/my-devdocs.git
cd my-devdocs
cargo build --release
```

The binary will be at `target/release/my-devdocs`.

## Usage

```sh
my-devdocs
```

On first launch, press `d` to open the download panel and install documentation sets.

## Keybindings

| Key | Action |
|---|---|
| Type anything | Search within current docset |
| `Enter` | Open selected entry / expand group |
| `↑` `↓` | Navigate list / scroll content |
| `j` `k` | Scroll content (in content panel) |
| `Space` / `PageDown` | Page down in content |
| `PageUp` | Page up in content |
| `Tab` / `Shift+Tab` | Cycle panel focus |
| `←` `→` | Switch panels horizontally |
| `d` | Open download panel |
| `Esc` | Back / clear search |
| `q` | Quit |
| `Ctrl+C` | Force quit |

### Download Panel

| Key | Action |
|---|---|
| Type anything | Filter available docsets |
| `Enter` | Install selected docset |
| `↑` `↓` | Navigate list |
| `Esc` | Close panel |

## Data Storage

Documentation data is stored in:

- **macOS**: `~/Library/Application Support/com.mydevdocs.my-devdocs/`
- **Linux**: `~/.local/share/my-devdocs/`

## Dependencies

- [ratatui](https://github.com/ratatui/ratatui) - Terminal UI framework
- [crossterm](https://github.com/crossterm-rs/crossterm) - Terminal manipulation
- [rusqlite](https://github.com/rusqlite/rusqlite) - SQLite with FTS5 support
- [reqwest](https://github.com/seanmonstar/reqwest) - HTTP client
- [html2text](https://github.com/nicoulaj/html2text) - HTML to text rendering
- [tokio](https://github.com/tokio-rs/tokio) - Async runtime

## License

MIT
