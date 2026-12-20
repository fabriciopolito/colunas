![Colunas](colunas.png)

# Colunas - a column-view file manager for Linux

> 🇧🇷 **Leia em português (Brasil): [README.pt-BR.md](README.pt-BR.md)**

**Quick Look** with the space bar · **edit text files** right from the preview, safely · **Shelf** · **compare and sync folders** · **file diff** · **Git projects** (read-only) · **batch rename** by example · **find duplicates** · **color tags** (the same ones Dolphin uses) · **copy queue** with pause and speed limit · **command palette** (Ctrl+P) · **integrated terminal** (F4) · **SMB/SFTP/FTP/WebDAV** · undo everything with Ctrl+Z

**Colunas** is a file manager for Linux, written in Rust with GTK3.
It uses column (Miller column) navigation, where every folder you open
appears in a new column to the right, and it follows your desktop's look:
the Linux theme, icons and colors.

Besides columns, it has Icons, List and Gallery views, tabs, a preview
pane (photos, SVG, syntax-highlighted code, music, text file editing), Quick
Look with the space bar, a command palette, batch rename, folder
comparison and sync, a Shelf for gathering files, color tags,
compress/extract, an integrated terminal and undo/redo.

## Demo video

https://github.com/user-attachments/assets/c6afb170-9e80-4163-92ca-23a64deaa2bc

## Screenshots

### Column navigation
![Column navigation](screenshots/0_navegacao.png)

### Context menu
![Context menu with open, rename, compare, copy, shelf and properties](screenshots/0_navegacao_menu_contexto.png)

### Integrated terminal
![Integrated terminal below the files, opened with “Open in Terminal”](screenshots/30_terminal_integrado_inferior.png)

![Integrated terminal on the right side of the window](screenshots/31_terminal_integrado_direita.png)

### Tags
![Tags](screenshots/20_etiquetas.png)

![Tags](screenshots/21_etiquetas.png)

![Tags](screenshots/22_etiquetas.png)

![Tags](screenshots/23_etiquetas.png)

### Code preview
![Code preview with syntax highlighting](screenshots/1_preview_code.png)

### Text preview
![Text preview](screenshots/2_preview_textos.png)

### Editing text files
![Editor window opened from the pencil in the preview pane, with the unsaved changes warning](screenshots/29_editar_arquivo.png)

### Image preview
![Image preview with photo metadata](screenshots/3_preview_imagens.png)

### Music player
![Music player in the preview pane](screenshots/4_preview_musica.png)

### Compare folders
![Compare and sync folders](screenshots/5_comparar_pastas.png)

### Compare files (diff)
![Double-clicking a differing file in the folder comparison opens the diff](screenshots/17_diff_1.png)

![Side-by-side diff with the differences highlighted](screenshots/17_diff_2.png)

### Git projects
![Git Project panel with the changes in groups and the branches, history and remotes windows](screenshots/35_git_window.png)

![Double-clicking a changed file in the Git panel compares it with the last commit](screenshots/35_git_diff.png)

### Batch rename
![Rename several files from an example](screenshots/6_renomear_em_lote.png)

### Command palette
![Command palette (Ctrl+P)](screenshots/7_paleta_comandos.png)

### Shelf (temporary holding area)
![Shelf for gathering files from different folders](screenshots/8_prateleira_area_temporaria.png)

### Connect to a remote server
![Connect to Server (SMB, SFTP, FTP, WebDAV)](screenshots/9_conectar_servidor_remoto.png)

![Connect to Server (SMB, SFTP, FTP, WebDAV)](screenshots/14_sftp.png)

### Search with advanced filters
![Search in the current folder and subfolders](screenshots/10_busca.png)

### Duplicate files
![Find duplicate files in the chosen folders](screenshots/15_duplicados.png)

### File operations
![Operation queue with pause, reordering and speed limit](screenshots/11_operacoes_de_arquivos.png)

### Operation history
![History of completed, cancelled and failed operations](screenshots/12_historico_de_operacoes.png)

### Conflict dialog
![Choose between merge, replace, keep both or skip when the item already exists](screenshots/13_janela_de_conflitos.png)

### Checksums
![MD5, SHA-1 and SHA-256 in the Properties window, with a field to verify the published hash](screenshots/19_somas_de_verificacao.png)

### English interface
![English interface with the context menu](screenshots/16_interface_ingles1.png)

### Colunas on other distributions
Ubuntu
![Ubuntu](screenshots/24_ubuntu.png)
![Ubuntu](screenshots/25_ubuntu.png)

Manjaro Xfce
![Manjaro XFCE](screenshots/26_manjaro.png)

Kubuntu KDE
![Kubuntu KDE](screenshots/27_kubuntu.png)
![Kubuntu KDE](screenshots/28_kubuntu.png)

CachyOS MATE
![CachyOS MATE, with the integrated terminal and two terminal tabs](screenshots/32_CachyOS_Mate.png)

openSUSE KDE
![openSUSE KDE](screenshots/33_Opensuse_KDE.png)

Zorin OS
![Zorin OS, with the integrated terminal and two terminal tabs](screenshots/34_ZorinOS.png)

## How it was made

I've always missed having a file manager on Linux that is lightweight, respects the desktop environment's visual identity, and, most importantly, offers a proper column view, making it possible to navigate through multiple directory levels quickly and intuitively without losing sight of the folder structure. I also wanted to bring advanced productivity features together in one place, without having to install several different applications.

Colunas was born out of this need. From the beginning, my goal was to develop an application that is genuinely useful for everyday use: productive, intuitive, fast, reliable, and well integrated with the system. And, of course, macOS Finder was one of my main inspirations.

I didn't want to create just another application with a nice-looking interface, but something that gives users the feeling that it truly belongs in the environment where it runs.

That's why one of the key design decisions was to follow the system's GTK theme, allowing Colunas to naturally adapt to the appearance of each desktop environment rather than imposing its own visual identity. I believe a good Linux application doesn't need to stand out because of how it looks, but because of the quality of the experience it provides and how well it integrates with the rest of the system.

I also believe in being transparent about the development process: Colunas is developed with the assistance of artificial intelligence, primarily Claude. I've never intended to hide that. On the contrary, I consider AI an important tool in the process, allowing me to dedicate more time to what I consider essential: evaluating decisions, testing features, identifying problems, and improving the user experience.

Before arriving at the current implementation, I had already designed some screens and started developing the application on my own. However, I couldn't achieve the result I had envisioned at the time. Switching to Rust made it possible to build a much more suitable foundation for what I had in mind for the project, both in terms of performance and integration.

There is still a lot of work ahead: improving the application, expanding testing across different distributions, preparing more installation packages, and improving the documentation. All of this is part of the project's ongoing evolution.

## Requirements

- Linux with GTK3. Built and tested on **Linux Mint (Cinnamon)**, and it also
  runs on Ubuntu, Kubuntu (KDE), Manjaro (Xfce), CachyOS (MATE), openSUSE
  (KDE) and Zorin OS (see the screenshots above). The `install-deps.sh`
  script below installs the dependencies on distributions that use `apt`,
  `pacman` or `zypper`.
- Rust (installed with rustup).
- GTK3, GtkSourceView 4 and GStreamer development libraries.
- To see SVG as an image: the gdk-pixbuf SVG loader (librsvg), which almost
  every desktop already has (`librsvg2-common` on Debian/Ubuntu/Mint,
  `librsvg` on Arch/Manjaro, `gdk-pixbuf-loader-rsvg` on openSUSE). Without
  it, SVG files are shown as code, with a notice.

## Installation

### 1. Install the dependencies (only once)

Download the `install-deps.sh` script and run it as your normal user (it
calls `sudo` when it needs to):

```bash
curl -fsSLO https://raw.githubusercontent.com/fabriciopolito/colunas/main/install-deps.sh
sh install-deps.sh
```

No `curl`? Use `wget https://raw.githubusercontent.com/fabriciopolito/colunas/main/install-deps.sh` instead. If you already cloned the repository,
just run `sh install-deps.sh` inside the `colunas` folder. It's a good idea
to read the script before running it (`less install-deps.sh`).

What the script does for you:

- **Detects your distribution** and uses its package manager: `apt`
  (Debian, Ubuntu, Linux Mint, Zorin OS, Pop!_OS), `pacman` (Arch, Manjaro,
  CachyOS, EndeavourOS) or `zypper` (openSUSE, GeckoLinux). On any other
  distribution it stops and says so, without changing anything.
- **Installs only what is missing**: compiler and build tools, `pkg-config`,
  `curl`, `git` and the GTK3, GtkSourceView 4 and GStreamer development
  libraries. If everything is already there, it changes nothing.
- **Optional extras**: File Roller and 7z support (to extract 7z, rar and
  other formats), Meld (the **Open in Meld** button when comparing files)
  and the VTE library (the integrated terminal; without it, “Open in
  Terminal” opens the system terminal). If one of them can't be installed,
  it just warns: Colunas works without them.
- **On Arch-based distributions** it has to run `pacman -Syu`, a full system
  update (Arch doesn't support partial updates). If that would also update
  Rust packages from your distribution, it asks first.
- **Checks the libraries** with `pkg-config` and stops with a clear message if
  any is still missing.
- **Rust:** if you already have any Rust installation (rustup, your
  distribution's `rustc`/`cargo`, `~/.cargo` or `~/.rustup`), it **does not
  touch it**: it only shows the versions found. If there is no Rust, it asks
  whether to install Rust + Cargo with rustup (the default answer is no).
  To skip the question, use `sh install-deps.sh --instalar-rust` (install)
  or `sh install-deps.sh --sem-rust` (don't install).

The script's messages are in Portuguese. If Rust was just installed, run
`source "$HOME/.cargo/env"` (or open a new terminal) before building.

### 2. Get the source code

```bash
git clone https://github.com/fabriciopolito/colunas.git
cd colunas
```

### 3. Build and try it

```bash
cargo run
```

### 4. Install it in the menu

```bash
./install.sh
```

The script builds in release mode, installs the program to
`~/.local/bin/colunas` and creates the menu entry (no `sudo`
needed). Then look for **Colunas** in the menu or run `~/.local/bin/colunas`.

To update, get the new version (`git pull`) and run `./install.sh` again. Or use **Help → Check for Updates → Update now**, which does the same (only when the repository has no local changes) and then offers to restart Colunas. `install.sh` leaves a record in `~/.local/share/colunas/` for this: if you installed with an older version of the script, run `./install.sh` once.

### Uninstall

```bash
rm ~/.local/bin/colunas ~/.local/share/applications/colunas.desktop
rm -r ~/.config/colunas        # optional: deletes the preferences (and the tag colors)
rm -r ~/.local/share/colunas   # optional: deletes the tag index
```

Tags remain stored in the files themselves (and Dolphin keeps showing
them).

## Shortcuts and behavior

### Navigation
| Action | How |
|---|---|
| Enter a folder (Columns) | Click it, or → arrow |
| Go back to the previous column | ← arrow |
| Open file / enter folder | Double-click, Ctrl+↓ or Ctrl+O |
| Go to the parent folder | Ctrl+↑ |
| Back / Forward | Alt+← / Alt+→ (or Ctrl+[ / Ctrl+]) |
| Type a path | Ctrl+L (accepts `~/Documents`) |
| Select by name | Type the first letters |
| Icons / List / Columns / Gallery | Ctrl+1 / Ctrl+2 / Ctrl+3 / Ctrl+4 (each folder remembers its own) |
| Expand/collapse a folder in List view | Click the triangle, or → / ← arrows |
| Open a folder in a new tab | Middle-click (in the views, sidebar and path bar) or context menu |
| Connect to a server (Windows/SMB, SSH/SFTP, FTP, WebDAV) | Ctrl+K |
| Show/hide hidden files | Ctrl+Shift+. or Ctrl+H (hidden items appear dimmed) |
| Hide / unhide an item | Context menu (uses the `.hidden` file, just like Nemo) |
| Home / Documents / Downloads / Desktop | Ctrl+Shift+H / Ctrl+Shift+O / Ctrl+Alt+L / Ctrl+Shift+D |
| Go to folder | Ctrl+Shift+G (or Ctrl+L) |
| Command palette: go to any folder or run a command | Ctrl+P (Enter opens it here, Ctrl+Enter in a new tab) |

### Files
| Action | How |
|---|---|
| Rename | Enter (the name is selected without the extension) |
| Rename several at once | Select the items and press Enter |
| Compare folders | Select two folders › context menu › Compare Folders (or “Compare With…” on a single one) |
| Move to Trash | Delete or Ctrl+Backspace (never deletes directly) |
| Copy / Cut / Paste | Ctrl+C / Ctrl+X / Ctrl+V (compatible with Nemo) |
| New folder | Ctrl+Shift+N |
| New folder with the selected items | Ctrl+Alt+N |
| Undo / Redo | Ctrl+Z / Ctrl+Shift+Z (copy, move, rename, trash, new folder, tags) |
| Empty Trash | Ctrl+Shift+Delete (asks for confirmation) |
| Restore (from the Trash) | Button in the Trash bar or context menu |
| Duplicate | Ctrl+D (“name copy.txt”) |
| Properties | Ctrl+I |
| Context menu | Right-click (Open, Open With…, Rename, Duplicate, Compress, Copy, Cut, Paste, Trash, New Folder, Open in Terminal, Properties) |
| Add to the Shelf | Ctrl+Shift+B, context menu, or drag onto the Shelf |
| Add/remove a tag | Ctrl+Alt+1 to Ctrl+Alt+7 (the first 7 tags), the dots in the context menu, or drag onto the tag in the sidebar |
| Remove all tags | Ctrl+Alt+0 |
| All tags, create a new one | Context menu › Tags… |
| Drag and drop | Moves on the same disk, copies to another disk. Hold Ctrl to copy, Shift to move, Ctrl+Shift to create a link |

### Editor window
| Action | How |
|---|---|
| Edit a text file | Pencil (**Edit file**) at the top corner of the text, in the preview pane |
| Save | Ctrl+S |
| Find in the file | Ctrl+F (Enter / Shift+Enter or Ctrl+G / Ctrl+Shift+G: next / previous; Esc closes the search) |
| Undo / Redo in the text | Ctrl+Z / Ctrl+Shift+Z (text only: does not undo file operations) |

### Window
| Action | How |
|---|---|
| Quick Look | Space (the arrows switch files; Space or Esc close it) |
| Search in the current folder and subfolders | Ctrl+F (Esc clears) |
| New tab / close tab | Ctrl+T / Ctrl+W (middle-clicking the tab also closes it) |
| Next / previous tab | Ctrl+PageDown / Ctrl+PageUp |
| New window | Ctrl+N |
| Preview pane | Ctrl+Shift+P |
| Sidebar / path bar / status bar | Ctrl+Alt+S / Ctrl+Alt+P / Ctrl+/ |
| Show/hide the Shelf | Ctrl+Alt+B |
| Show/hide the integrated terminal | F4 or View › Terminal |

### Integrated terminal
| Action | How |
|---|---|
| Open the terminal in a folder | Context menu › Open in Terminal (on a folder or on the empty area), palette, or F4 |
| Hide / show | F4 (inside the terminal, only when the shell is at the prompt) or the × in its header |
| Bottom / right side | Button in the terminal's header (drag the divider to resize) |
| New tab / close tab | Ctrl+Shift+T / Ctrl+Shift+W (or the × on the tab) |
| Next / previous tab | Ctrl+PageDown / Ctrl+PageUp |
| Copy / Paste | Ctrl+Shift+C / Ctrl+Shift+V (or right-click) |
| Larger / smaller / normal text | Ctrl++ / Ctrl+− / Ctrl+0 |
| Insert a file's path | Drag the file onto the terminal |
| Open in a separate window | Button in the terminal's header |

## Features

**Recent** (sidebar) shows the files you used lately, newest first. The
preview pane shows **photo metadata** (dimensions, camera, lens, date,
exposure, aperture, ISO, location) and **folder sizes**; in List view,
folder sizes are calculated too (turn it off in ≡ › View › Calculate Folder
Sizes).

When you enter a folder (Icons, List and Gallery), the new content
**slides in** from the right; when you go back, from the left. The effect
follows the “Enable animations” option in Cinnamon's System Settings.

**Command palette (Ctrl+P).** Type part of a folder name (“tax inv” finds
`~/Documents/Finance/2026/Tax invoices`) or of a command (“hidden”, “new
tab”, “gallery”). The folders you use most and most recently come first;
the other folders in your home directory are found too, even if you have
never opened them. Separate terms must appear in the order of the path,
and the last one must be in the folder name. Starting with `/` or `~`, it
offers to go straight to the typed path.

**Shelf (Ctrl+Alt+B).** A tray on the right for gathering files from
different folders while you browse. Drag files onto it (or use
Ctrl+Shift+B); then drag them to the destination, or open the destination
folder and click **Copy Here** or **Move Here** (with items selected on the
Shelf, only those go). Adding something to or removing it from the Shelf
never touches the file. The Shelf is shared by all windows, stays there
after you close Colunas, and removes on its own the items that were moved
or deleted. Double-clicking an item shows it in its folder; Delete removes
it from the Shelf.

**Batch rename.** With several items selected, Enter opens the rename
dialog: you rename the first one as an example and Colunas infers the rule
for the others, showing all the new names before applying them. Examples:
“IMG_4821” → “Beach_4821” replaces “IMG” with “Beach” in all of them;
“IMG_4821” → “Beach 01” numbers them 01, 02, 03…; “report” → “2023 report”
puts “2023 ” before each name. Under **Advanced** you can write the rule
with the placeholders `{nome}` (name), `{n}` (or `{n:3}` for 001), `{num}`
(the number already in the name), `{data}` (date) and `{hora}` (time) (from
the photo, or from the modification date), `{camera}` and `{pasta}`
(folder), and sort by name or by date. Each file's extension is kept,
conflicts are shown with a warning before applying, and a single Ctrl+Z
undoes everything.

**Where the file came from.** The preview pane shows an **Origin**
section: the site the file was downloaded from, the URL and the page, and
which programs it has been opened with (how many times and when). The site
is written to the file by Chrome, Chromium, Brave and Edge (and by
`wget --xattr` and `curl --xattr`); Firefox does not always write it. In
**Downloads**, List view gets an **Origin** column: click its header to
group the downloads by site.

**Code preview.** Text files appear in the pane with the syntax
highlighting of Mint's Text Editor (Xed) (PHP, shell, Python, Rust,
JavaScript, HTML, CSS, JSON, SQL, Markdown and many others) and with line
numbers. The color scheme is the same one chosen in Xed (or a light/dark
one matching the theme). The excerpt fills the free space in the pane, and
the file information sits right below it. When you hover over the text,
the pane smoothly widens until the text is 900 px wide (if the window has
room), and goes back to its previous size when the mouse leaves.

**SVG preview.** `.svg` and `.svgz` files appear in the pane as an image,
on a checkerboard background (transparent drawings don't vanish in dark
themes), keeping their aspect ratio and at the screen's resolution,
including HiDPI. The **Image | Code** buttons at the top of the pane switch
to the source code, with syntax highlighting; your last choice is kept
until you close Colunas. The **Image Details** section shows the
dimensions. Quick Look (Space), Gallery view and thumbnails also show the
rendered SVG, and the thumbnail is redone when the file changes.

Safety comes first: the SVG is rendered by librsvg in a separate process,
with no browser engine and no JavaScript, and nothing is run, read from
other files or fetched from the network. Before rendering, Colunas removes
scripts, event attributes (`on*`), `foreignObject`, animations, external
style sheets and any reference to another file or address (only images
embedded in the SVG itself are kept); external XML entities are never read.
Rendering has a 5-second deadline and a memory limit, and stops right away
when you select another item. If the SVG is too large (over 8 MB), invalid,
too complex (entities that multiply, circular `<use>`) or takes too long,
the pane shows the code with a small notice; when something was removed,
the notice says “Active or external parts of the SVG were ignored”.

**Editing text files.** Text files get a pencil (**Edit file**) at the top
corner of the text, in the preview pane. It opens the file in its own
editor window; the preview pane and Quick Look stay read-only. The window
has **Save** (Ctrl+S), **Save and keep a copy** (keeps the previous file as
“name (original).txt”, then “name (original 2).txt”…, never overwriting a
copy), **Revert changes** (goes back to the file's content; Ctrl+Z undoes
it) and **Search** (Ctrl+F, including in unsaved text). While there are
changes, a bar says “Changed, not saved yet” and the title gets a “•”; both
go away if the text becomes identical to the file again. Closing with
changes asks **Save / Discard / Keep Editing** (Esc also means Keep
Editing), and session logout is postponed.

When in doubt, the editor does not open. It only edits files it can save
without damaging them: known text formats (txt, md, json, csv, xml, yaml,
code, scripts, configuration, subtitles…), in UTF-8 (with or without BOM),
without null bytes, with a single kind of line ending (LF or CRLF), up to
1 MiB, on a local disk (not on network or FUSE folders), with a single name
(no symbolic link or hard link), owned by you and by one of your groups.
When something doesn't match, a tooltip tells you why. On save, the BOM,
the line endings and the newline at the end of the file stay as they
were; JSON is only saved if it is valid (the error shows line and column);
and if the file changed on disk after it was opened, nothing is written
(you can copy your text or reload the one on disk). The text is written to
a temporary file with the same permissions, group, ACL and tags as the
original and swapped in atomically: if something fails midway, the
original stays intact.

**Integrated terminal (F4).** “Open in Terminal” opens a terminal inside the
window, below the files or on the right (the button in its header switches
sides; drag the divider to resize; side and size are remembered), so you can
run a quick command without switching windows. It is the same engine as
GNOME Terminal (VTE), running your own shell with the font and colors of
GNOME Terminal's default profile. It has tabs (Ctrl+Shift+T, Ctrl+Shift+W,
Ctrl+PageUp/PageDown), copy and paste (Ctrl+Shift+C / Ctrl+Shift+V or
right-click), text zoom (Ctrl++ / Ctrl+− / Ctrl+0), and dragging files onto
it types their paths. F4 hides and shows it without closing the shells;
typing `exit` closes the tab.

It is careful by design. While the terminal has the focus, every key goes to
it: Ctrl+Z, Ctrl+D or Ctrl+W belong to the shell and never undo, duplicate
or close anything in Colunas. Nothing is ever typed into a shell on its own:
“Open in Terminal” goes back to a tab already in that folder or opens a new
tab there. Dragged paths are typed in quotes, without Enter, and only in
bash or sh (names with line breaks are left out). Closing a tab or the
window while a program is running asks first. If the integrated terminal
can't start (missing VTE library, unusable shell, no PTY), the system
terminal opens in the same folder instead.

**Music.** MP3 files (and other audio formats the system can play) get a
player in the pane: play/pause, stop (back to the start), a timeline to
seek forward or back, and the current and total time. The album cover
appears in place of the icon, and the **Music** section shows title,
artist, album, year and genre. With **View › Play Music When Selected**
turned on, the music starts on its own when you select the file. Only one
plays at a time, and it stops when you switch files.

**Compress and extract.** “Compress…” (context menu or palette) asks
for the name, the format (.zip, .tar.gz, .tar.xz, .tar.bz2 or .tar) and the
compression level (fast, normal or maximum); pressing Enter creates a
standard .zip with UTF-8 file names: accented characters show up correctly
on any system and in any archiver. No external program is needed, and an
existing file is never replaced. “Extract Here” appears when
the selected items are archives: zip, tar, tar.gz (tgz), tar.bz2, tar.xz,
.gz, .bz2 and .xz are extracted by Colunas itself; if the content is a
single item, it goes straight into the folder, otherwise it goes into a
folder named after the archive (nothing is replaced: if the name already
exists, a number is added). For 7z, rar and others, Colunas uses Mint's
Archive Manager (File Roller, installed by `install-deps.sh`). Both
operations run in the background, with a progress bar and Cancel, and
Ctrl+Z sends the result to the Trash.

**View archive contents.** In the preview pane and in Quick Look, zip, tar,
tar.gz, tar.bz2 and tar.xz get a “View contents” button that shows the
folders and files inside (the choice carries over to the next ones until
Colunas is closed). Before the button is offered, the whole archive is
checked in a separate process with memory, CPU and time limits: if it is
damaged, too large (compressed tar over 128 MB) or has more than 20,000
items, a notice replaces the button.

**File operations.** Copies, moves, compressions and extractions appear
together in a single window (it opens on its own when something takes
longer than half a second, or from the palette: “File Operations”). Copy,
move to another disk, compress and extract go into a **queue** and run one
at a time, so they don't compete for the disk; the waiting ones can be
moved up or down in the queue. Moving to the Trash and moving within the
same disk don't wait. Each operation shows its speed and time remaining,
and can be **paused** (it stops in the middle of the file and resumes from
the same point) or cancelled. At the bottom is the **speed limit** (1 to
100 MB/s), which is remembered. Closing the window cancels nothing: while
there are operations, a **progress circle** appears in the toolbar (next to
the view buttons) and fills up as they progress; clicking it reopens the
window, which is also in the ≡ menu and in the palette. When copying
between local folders, a file only gets its final name once it is
complete: cancelling never leaves a half-written file, and permissions,
timestamps and download origin are preserved.

**Search with filters (Ctrl+F).** When you enter the Search field, it
widens and a bar appears at the top of the folder: on the left, where the
search runs; next to it, the buttons **Type** (folder, image, video, music,
document, text and code, archive), **Size** (larger or smaller than a value
in KB, MB or GB; applies to files only), **Modified** (today, last 7 or 30
days, this year, more than 1 year ago, or between two dates) and **.\***
(name as a regular expression, e.g. `^IMG_\d+\.jpe?g$`; case-insensitive).
Each button shows the chosen filter in bold. With any filter on, the search
works even without typing anything: for example, all videos larger than
1 GB. **Clear** resets the filters to their defaults; **✕** (or Esc) closes
the search.

**Color tags.** Files and folders can have tags, such as “Urgent” or
“Project X”, each with a color. They appear as dots next to the name, in
every view and in the search results. There are 7 tags to start with,
named after colors (Red, Orange…), which you can rename as you like.

- **Adding and removing:** click a dot at the end of the context menu
  (hovering shows the name and shortcut), use Ctrl+Alt+1 to 7, or drag the
  files onto the tag in the sidebar. With several items selected, the dot
  shows ✓ if all of them have the tag and – if only some do.
- **Tags…** (context menu or palette) shows all tags with checkboxes; type
  a new name and press Enter to create a tag. The preview pane and
  Properties show the item's tags, with an **Edit…** link.
- **Manage Tags** (the **Manage…** button in the Tags dialog, “All Tags…”
  in the sidebar or the palette): create, rename, change the color, change
  the order (it defines the Ctrl+Alt+1…7 shortcuts) and delete. Renaming or
  deleting also updates the files that have the tag.
- **Sidebar:** the **Tags** section lists them all; one click shows the
  files with that tag, from every folder.
- Adding and removing tags can be undone with Ctrl+Z.

Tags are stored **in the file itself**, in the `user.xdg.tags` extended
attribute (the freedesktop.org standard, the same one used by KDE's
Dolphin). That's why they work on any distribution, show up in Dolphin and
vice versa, and travel with the file when you move or copy it through
Colunas, with `cp -a` or with `rsync -X`. Colors and order are stored in
`~/.config/colunas/etiquetas.ini`. Limitations: FAT/exFAT USB drives, NTFS
disks, network servers and links can't store tags (the option appears
disabled), and zip, Git and cloud services don't carry them along. The
sidebar list comes from an index that Colunas builds from the folders you
open and your searches: a file tagged in another program, in a folder you
have never opened in Colunas, only appears there after you open that
folder.

**Item already exists.** When copying, moving or creating a link in a
place that already has an item with the same name, Colunas asks item by
item, showing the existing one and the new one side by side (size, date
and which one is newer). Files: **Replace**, **Replace If Older** (only
replaces if the existing one is older; otherwise skips), **Keep Both** (the
new one gets a number in its name), **Skip** or **Cancel**. Folders:
**Merge** (combines the contents; duplicate items inside are asked about
again), **Replace** (the existing folder goes to the Trash), Keep Both,
Skip or Cancel. Checking **Do the same…** applies the choice to the next
duplicate files (or folders) in the same operation. When moving with merge,
whatever was skipped stays at the source. A merged folder is not included
in Ctrl+Z (undoing would also take away what was already there).

**Administrator mode.** When copying, moving, creating a link, renaming,
creating a folder or deleting fails for lack of permission (system
folders, another user's files), Colunas offers **Do It as
Administrator…**: the system asks for the password once (the same dialog
as Nemo's “Open as Root”) and all the denied items are processed at once.
Moving to the Trash does not exist as administrator: in that case the offer
is **delete permanently**, and the dialog warns you. What is done as
administrator shows up in the history, but cannot be undone with Ctrl+Z.
This only applies to local folders.

**Operation history.** In the ≡ menu (or in the palette: “Operation
History”) is the list of what has already been done: copy, move, create
link, Trash, restore, delete, empty Trash, compress, extract, rename (a
batch rename becomes a single line) and new folder. Each line says what
happened (“photo.jpg” copied to “Downloads”), when, the size, how long it
took and whether it was cancelled or had errors. The folder button shows
the item where it is; the warning button lists the errors. “Clear History”
only erases the list, never the files. The 500 most recent operations are
kept.

**Compare files.** With two files selected, context menu › **Compare
Files** (with just one, **Compare With…** asks for the other; also from the
palette). Both appear side by side, with lines aligned and scrolling
together: removed in red, added in green, changed in blue, and within a
changed line the words that changed are emphasized. It has syntax
highlighting (Xed's), line numbers, next/previous difference (Alt+↓ / Alt+↑
or F7 / Shift+F7) and **Ignore whitespace**. In the folder comparison,
double-clicking a differing file opens this comparison. Binary files
(images, PDF…) or files larger than 20 MB are not shown: Colunas only says
whether they are identical. To edit and merge the changes, if Meld is
installed (`sudo apt install meld`), an **Open in Meld** button appears.

**Git projects.** In a folder that is part of a Git project, the path bar
shows a badge with the current branch on the right. Click it (or
≡ › View › Git Project Panel) to open the **Git Project** panel, next to
the Shelf. It shows the branch and its upstream branch (how many commits
ahead or behind, and when the server was last fetched), the last commit
(hash, message, author and date), a merge, rebase, cherry-pick or revert
in progress, with the conflicted files, and the changed files in three
groups: **Staged for commit**, **Not staged** and **Untracked**.
Double-clicking a changed file compares it with the last commit; for a
staged file, it compares the last commit with the staged version. The
**Branches**, **History** (the 500 most recent commits) and **Remotes**
buttons open windows with the lists. Everything can be copied: with each
row's button, with Ctrl+C on the selected row, or with **Copy all**. ⟳
reads the repository again (F5 in the windows).

The panel **only reads**: it doesn't commit, switch branches or fetch
anything from the server. It doesn't need the `git` program, because the
reader is built into Colunas. It runs in a separate process, with memory
and time limits, and never runs anything configured in the project
(hooks, filters). Passwords and tokens in URLs are not shown. For safety,
repositories owned by another user or with the work tree somewhere else
are not read, and folders on remote servers don't show the badge. The Git
comparison doesn't offer Meld: the last-commit side is a temporary copy,
deleted when the window closes.

**Find duplicates.** Context menu on one or more folders › **Find
Duplicates…** (on the folder background: “Find Duplicates in This
Folder…”; also from the palette). The search only compares files inside the
folders listed under **Search in**, at the top of the window: to find the
copy of a folder that lives somewhere else, use **+ Add Folder…** (or
select both folders before opening it). It finds files with identical
content, byte for byte: first by size, then by the beginning and end of
each file and, finally, by the whole content (SHA-256), with progress and
Cancel. Hard links (the same file under two names) don't count, because
deleting one frees no space. Groups are sorted by the space they free up.
**Nothing comes pre-selected**: mark the copies you want to delete by hand
or pick a rule (keep the oldest, the newest, or those in a given folder)
and click **Apply**. You can never mark every copy in a group. The marked
files go to the **Trash** after confirmation (and Ctrl+Z undoes it).
Double-clicking shows the copy in its folder; Space opens Quick Look.
Photos that are merely similar (resized, re-saved) are not found.

**Compare folders.** Shows side by side what exists in only one folder,
what is different (and which side is newer) and, if you want, what is
identical. Each line suggests copying to the right (→) or to the left (←);
click the arrow to switch direction or to do nothing. **Synchronize…**
performs the copies. Nothing is deleted: a file that will be replaced goes
to the Trash first (if that isn't possible, it is not replaced).

Folders refresh on their own when something changes. In Columns view, the
selected path is shown in gray and only the active column uses the accent
color. In the sidebar, hover over a heading to hide/show the section.

## Language

Colunas is available in 9 languages: **Português (Brasil)**, **English**,
**Español**, **Deutsch**, **Français**, **Italiano**, **Русский**,
**简体中文** (Simplified Chinese) and **日本語**. On first run it follows the
operating system's language, in any regional variant (Portuguese from
Portugal, Spanish from Mexico, German from Austria...). For Chinese, only
Simplified is available: systems set to Traditional Chinese (Taiwan, Hong
Kong, Macau) start in English, and so does any other language, or a language
that can't be determined. The language is read from the `LANGUAGE`, `LC_ALL`,
`LC_MESSAGES` and `LANG` environment variables (in that order, as gettext
does) and, if none of them names a language, from the system locale files
(`~/.config/locale.conf`, `/etc/locale.conf`, `/etc/default/locale`,
`/etc/sysconfig/i18n`, `/etc/env.d/02locale`, `/etc/locale`).

To switch, use **Edit → Language** (**Editar → Idioma**). The change takes
effect immediately: the windows are rebuilt in the new language, with the
same tabs, and the choice is saved. Dates, times, numbers and sizes also
follow the language ("21/11/2026 às 14:05" and "2,3 MB" in Portuguese, "Nov
21, 2026 at 2:05 PM" and "2.3 MB" in English), as do GTK's own strings (file chooser, text field
menus), as long as the system has GTK's translations for that language.

Translations live in `po/`, one file per language (gettext format, embedded
in the program at build time). A string missing from a language is shown in
English. In the code, strings go through `tr!("…")` (or `trn!` for
singular/plural, and `trc!("context", "…")` when the same string needs
different translations, such as “Voltar” = “Back” or “Keep Editing”); the
test `cargo test todos_os_textos_tem_traducao` flags any marked string that
doesn't have a translation yet in any of the languages.

## Configuration

Colunas stores in `~/.config/colunas/`:

- `colunas.ini` — window size, sidebar, default view, column widths,
  visible panes, hidden files, language, integrated terminal side and size;
- `pastas.ini` — the view chosen for each folder;
- `sessao.ini` — open windows and tabs (reopened at startup);
- `frequentes.tsv` — folders you opened, how many times and when (palette);
- `prateleira.txt` — Shelf items;
- `historico.tsv` — operation history (the 500 most recent).

You can delete any of these files to go back to the defaults.

## Performance

- Search results come in batches (300 every 60 ms) and sorting is
  suspended until the search finishes, so the window stays responsive
  while you type.
- Sorting uses a precomputed natural sort key ("photo2" comes before
  "photo10").
- Thumbnails and folder sizes are applied in batches, not one by one.
- Known limitation: in Icons and Gallery views, folders with around 10,000
  items still take about 3 seconds to build the grid.

## Project structure

- `src/main.rs` — starts the application
- `src/i18n.rs` and `po/*.po` — languages: translation, system language detection, dates, numbers and sizes
- `src/window.rs` — window, toolbar, tabs, actions and shortcuts
- `src/tab.rs` — a tab: views, history, search, Ctrl+L, status
- `src/sidebar.rs` — Places, Bookmarks, Devices, Trash, Tags
- `src/column_view.rs` — column view
- `src/folder_view.rs` — List (with triangles), Icons and Gallery views (and search results)
- `src/item_view.rs` — keys, context menu and renaming (shared by the views)
- `src/pathbar.rs` — clickable path bar
- `src/preview.rs` — preview pane
- `src/audio.rs` — music player in the preview pane
- `src/quicklook.rs` — Quick Look (space bar)
- `src/svg_preview.rs` — SVG as an image, safely: cleanup, limits and rendering in a separate process
- `src/editor.rs` — text editing: what can be edited and safe saving
- `src/editor_window.rs` — editor window (save, keep a copy, search, warning on close)
- `src/terminal.rs` — integrated terminal (VTE): panel, tabs, keys, dropping files, fallback to the system terminal
- `src/archive.rs` — compress (zip, tar, tar.gz, tar.bz2, tar.xz) and extract (the same, plus gz, bz2, xz)
- `src/archive_browse.rs` — “View contents” of archives (separate process with limits) and dragging items out to extract
- `src/compress_dialog.rs` — “Compress” dialog (name, format, level)
- `src/batch_rename.rs` — rename several items from an example
- `src/compare.rs` — compare and sync folders
- `src/file_diff.rs` — compare two text files side by side
- `src/git.rs` — Git projects: finding the project, reading it in a separate process (with limits) and checking what it returns
- `src/git_panel.rs` — path bar badge and “Git Project” panel (changes, last commit, comparison)
- `src/git_lists.rs` — reading branches, history and remotes
- `src/git_windows.rs` — Branches, History and Remotes windows
- `src/duplicates.rs` — find duplicate files and choose what goes to the Trash
- `src/provenance.rs` — where the file came from and what it was opened with
- `src/palette.rs` — command palette (Ctrl+P)
- `src/frecency.rs` — folder memory and home folder index (for the palette)
- `src/shelf.rs` — Shelf
- `src/search.rs` — search by name, regular expression, type, size and date
- `src/search_filters.rs` — search filter bar
- `src/file_ops.rs` — copy, move, trash, rename, compress, clipboard
- `src/jobs.rs` — operation queue: progress window, pause, cancel, speed limit
- `src/conflict.rs` — “Item already exists” dialog (replace, merge, keep both, skip)
- `src/admin.rs` — do as administrator (pkexec) what failed for lack of permission
- `src/oplog.rs` — operation history (writing and reading)
- `src/history.rs` — operation history window
- `src/dnd.rs` — drag and drop
- `src/properties.rs` — Properties window
- `src/thumbnails.rs` — thumbnails (freedesktop cache + generation with gdk-pixbuf; SVG through `svg_preview.rs`)
- `src/render.rs` — theme colors for the gray selection, the ">" arrow and thumbnails
- `src/undo.rs` — undo/redo
- `src/trash.rs` — Trash: restore and empty
- `src/transition.rs` — slide effect when entering/leaving folders
- `src/settings.rs` — preferences, per-folder view, session and recent servers
- `src/photo_info.rs` — photo metadata (EXIF)
- `src/connect_server.rs` — Connect to Server
- `src/listing.rs`, `src/util.rs` — folder listing and helper functions
- `colunas.desktop` and `install.sh` — menu entry and installation

## License

Distributed under the MIT License. See the [LICENSE](LICENSE) file.
