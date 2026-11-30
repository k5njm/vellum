# Vellum

A fast, **100% local**, memory-safe Rust WYSIWYG Markdown editor inspired by Typora, built natively with `egui` + `wgpu`.

## Features

- **Typora-style Seamless WYSIWYG**: Headings (`# `–`###### `), lists (`- `, `1. `), interactive task checkboxes (`- [ ] `), blockquotes (`> `), syntax-highlighted fenced code blocks (```` ```rust ````), editable GFM tables (`| a | b |`), local inline images, and horizontal rules (`---`).
- **Instant Source Mode (`Ctrl+/`)**: Switch seamlessly between WYSIWYG and syntax-highlighted raw Markdown.
- **Files & Outline Sidebar (`Ctrl+Shift+L`)**: Browse local folders and jump directly to document headings.
- **Safe & Offline by Design**:
  - Zero network requests; remote image URLs are blocked automatically.
  - Atomic crash-safe file writes (`write` + `sync_all` + `rename`) and local crash-recovery snapshots.
  - External disk modification detection with non-destructive reload prompts.
  - Strict `ammonia` HTML sanitization + Content-Security-Policy on HTML & PDF exports.
- **Live Omarchy Theme Sync**: Reads `~/.local/state/omarchy/current/theme/colors.toml` and Hyprland corner rounding live.
- **HTML & PDF Export**: Export directly from the File menu or headlessly from the CLI.

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+/` | Toggle WYSIWYG / Source Mode |
| `Ctrl+S` / `Ctrl+Shift+S` | Atomic Save / Save As |
| `Ctrl+O` / `Ctrl+Shift+O` | Open File / Open Folder |
| `Ctrl+N` | New Document |
| `Ctrl+Shift+L` | Toggle Files & Outline Sidebar |
| `Ctrl+F` / `Ctrl+H` | Find / Replace |
| `F8` | Focus Mode |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo / Redo |
| `Ctrl+B` / `Ctrl+I` / `Ctrl+E` | Bold / Italic / Inline Code |
| `Ctrl+K` / `Ctrl+Shift+X` | Insert Link / Strikethrough |
| `Ctrl+1..6` / `Ctrl+0` | Heading 1–6 / Paragraph |
| `Ctrl+Shift+C` / `Ctrl+Shift+T` | Insert Code Block / Table |
| `Ctrl+Shift+Q` | Toggle Blockquote |
| `Tab` / `Shift+Tab` | Indent / Outdent List Item |
| `Ctrl+Enter` | Exit Code Block |
| `F1` | Show Shortcuts Overlay |

## Build & Install

```bash
cargo build --release
./install.sh
```

## Headless CLI Export

```bash
vellum notes.md --export-html notes.html
vellum notes.md --export-pdf notes.pdf
```
