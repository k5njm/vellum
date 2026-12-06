# Vellum

A quiet, **100% local**, memory-safe Rust Markdown editor built natively with `egui` + `wgpu`, pairing full GFM WYSIWYG rendering with a minimal, distraction-free writing canvas.

## Features

- **Minimal Distraction-Free Canvas**: No top menu bar or toolbar clutter—just a centered writing column synced live to Omarchy’s `colors.toml` and Hyprland corner rounding.
- **Quiet Bottom Controls**:
  - Bottom-left icon strip: **Save** (`Ctrl+S`), **Open** (`Ctrl+O`), **Typography `A`** (`Sans`, `iA Writer Duo`, `iA Writer Mono`), **Sidebar / Outline** toggle (closed by default, `Ctrl+Shift+L`), **WYSIWYG / Code** toggle (WYSIWYG by default, `Ctrl+/`), and **`⋯`** menu (New, Open Folder, Save As, Insert Image, Find & Replace, Focus Mode, HTML/PDF Export, Shortcuts `F1`).
  - Bottom-right word count (with character count & reading time on hover).
- **Two Editing Modes (`Ctrl+/`)**:
  - **WYSIWYG (default)**: Full rendered Markdown—headings (`# `–`###### `), lists (`- `, `1. `), interactive task checkboxes (`- [ ] `), blockquotes (`> `), syntax-highlighted fenced code blocks (```` ```rust ````), editable GFM tables (`| a | b |`), local inline images, and horizontal rules (`---`).
  - **Code (Omawrite-style)**: Live-formatted Markdown using iA Writer Mono S where headings, bold, italic, inline code pills, links, tables, and fenced code blocks style in place while keeping every raw Markdown character visible.
- **Safe & Offline by Design**:
  - Zero network requests; remote image URLs and CSS `url(...)` exfiltration are blocked in both the editor and HTML/PDF exports.
  - Atomic crash-safe file writes (`O_EXCL` + `sync_all` + `rename` + parent dir sync, preserving symlinks) and local crash-recovery snapshots.
  - External disk modification & deletion detection with non-destructive reload prompts.
  - Strict `ammonia` HTML sanitization + Content-Security-Policy on HTML & PDF exports.
- **Responsive on Wayland / Hyprland**: Async file dialogs, background PDF export, and focus-aware rendering prevent "Application Not Responding" stalls.

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+/` | Toggle WYSIWYG / Code Mode |
| `Ctrl+S` / `Ctrl+Shift+S` | Atomic Save / Save As |
| `Ctrl+O` / `Ctrl+Shift+O` | Open File / Open Folder |
| `Ctrl+N` / `Ctrl+Q` | New Document / Quit |
| `Ctrl+Shift+L` | Toggle Outline & Files Sidebar |
| `Ctrl+F` / `Ctrl+H` | Find / Find & Replace |
| `F1` / `Esc` | Shortcuts Overlay / Close Overlay |
| `F8` | Focus Mode (WYSIWYG) |
| `Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` | Undo / Redo |
| `Ctrl+B` / `Ctrl+I` / `Ctrl+E` | Bold / Italic / Inline Code (WYSIWYG) |
| `Ctrl+K` / `Ctrl+Shift+X` | Insert Link / Strikethrough (WYSIWYG) |
| `Ctrl+1..6` / `Ctrl+0` | Heading 1–6 / Paragraph (WYSIWYG) |
| `Ctrl+Shift+C` / `Ctrl+Shift+T` | Insert Code Block / Table (WYSIWYG) |
| `Ctrl+Shift+Q` | Toggle Blockquote (WYSIWYG) |
| `Tab` / `Shift+Tab` | Indent List / Navigate Table Cells |
| `Shift+Enter` / `Ctrl+Enter` | Soft Line Break / Exit Code Block |

## Build & Install

```bash
./install.sh
```

## Headless CLI Export

```bash
vellum [FILE_OR_FOLDER]
vellum notes.md --export-html notes.html
vellum notes.md --export-pdf notes.pdf
```
