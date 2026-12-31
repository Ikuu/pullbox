<p align="center">
  <img src="packaging/pullbox.svg" width="96" alt="">
</p>

<h1 align="center">Pullbox</h1>

<p align="center">
  <a href="https://github.com/Ikuu/pullbox/actions/workflows/ci.yml"><img src="https://github.com/Ikuu/pullbox/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-blue.svg" alt="MIT licence"></a>
</p>

A Linux desktop app for organising, tagging and compressing comics and manga.

Point Pullbox at the folders where you keep your CBZ and CBR files. Browse
by cover, find gaps in a series and see what's due next. When new issues
arrive, **Tidy Up** helps you tag them, remove unwanted pages and save space.

Built with Rust, [egui](https://github.com/emilk/egui) and SQLite.

## Features

- **Browse your library** as a sortable list or a grid of covers. Search by
  series, title, publisher, writer, story arc or file name.
- **Recently Added** shows your latest arrivals. **To Tidy** keeps track of
  new files that still need attention.
- **Edit Info** changes the `ComicInfo.xml` in one CBZ or several at once.
  Look up comics on [ComicVine](https://comicvine.gamespot.com/), fill gaps
  with [Metron](https://metron.cloud) and tag manga with [AniList](https://anilist.co/).
- **Story Arcs** lets you group manga volumes and chapters into named arcs.
  Export your choices and reuse them on another copy of the series.
- **Pull List** tracks new, upcoming and missing issues in the series you
  follow. It also tracks manga chapters through
  [MangaUpdates](https://www.mangaupdates.com/) and your
  [Suwayomi](https://github.com/Suwayomi/Suwayomi-Server) server.
- **Check Series** finds gaps and duplicates, taking annuals, trades and
  omnibuses into account.
- **Edit Pages** lets you pick a cover, rearrange pages and remove adverts.
  Mark an unwanted page once to find similar pages in other comics.
- **Check Archives** finds damaged files, unreadable pages, junk files and
  incorrect page counts.
- **Convert CBRs to CBZ** and compress pages as AVIF. Pullbox keeps the
  original page whenever the AVIF would be as large or larger.
- **Library Stats** shows where the space goes and how much compression
  has saved, for one folder or the whole library.
- **KDE integration** follows changes to your colours, font and icon theme.
  Other desktops use Breeze Dark colours and the system font.

## Requirements

The [AppImage](https://github.com/Ikuu/pullbox/releases/latest) includes
the tools and libraries below. Both release packages run on x86-64 Linux
with glibc 2.39 or newer.

For the tarball or a source build, install `dav1d` for AVIF covers, `unrar`
for CBR files and `avifenc` from libavif for compression.

**Arch Linux**

```sh
sudo pacman -S --needed dav1d unrar libavif
```

**Debian / Ubuntu**

```sh
sudo apt install libdav1d7 unrar libavif-bin
```

Building from source also needs [Rust](https://rustup.rs/) 1.95 or newer
and the dav1d development files. Arch includes them in `dav1d`. On Debian
or Ubuntu, install `libdav1d-dev`.

## Building and installing

Download the AppImage or tarball from the
[latest release](https://github.com/Ikuu/pullbox/releases/latest).

### AppImage

Make the file executable and run it directly.

```sh
chmod +x pullbox-*-x86_64.AppImage
./pullbox-*-x86_64.AppImage
```

To add the AppImage to your launcher, use a tool such as
[Gear Lever](https://flathub.org/apps/it.mijorus.gearlever).

### Tarball

Unpack the binary and install it for your user account.

```sh
tar xzf pullbox-*-linux-x86_64.tar.gz
cd pullbox-*-linux-x86_64
./install.sh
```

### From source

Clone the repository and run the installer to build a release binary.

```sh
git clone https://github.com/Ikuu/pullbox.git
cd pullbox
./install.sh
```

To try Pullbox without installing it, run `cargo run --release --locked`
from the source directory.

The installer puts the binary, launcher and icon under `~/.local`. Set
`PREFIX` to choose another location. Run `./install.sh --uninstall` with
the same prefix to remove the app and keep your library and settings.

## Usage

1. Choose **File → Add Library Folder…** and tell Pullbox whether the folder
   contains comics or manga. The first scan runs in the background.
2. Browse the covers or press `Ctrl+F` to search. Double-click a comic to
   edit its details, or select several and press `Ctrl+I`.
3. For ComicVine lookups, enter a [free API key](https://comicvine.gamespot.com/api/)
   in **File → Settings…**. AniList lookups need no account.
4. Open **To Tidy** for new arrivals, or select comics and choose **Tidy Up…**.
   Review matches and unwanted pages before applying changes. Choose which
   steps to run in **Settings → Tidy Up**.
5. Open **Pull List** in the sidebar and choose the series you want to follow.

### AVIF compression

Select one or more comics and choose **Comic → Compress to AVIF…**. The
same presets are available in **Settings → Tidy Up**.

| Preset | When to use it |
| --- | --- |
| **Compact** | Spend more time encoding when storage space matters most. |
| **Balanced** (default) | Speed up everyday conversions while keeping file sizes close to Compact. |
| **Fast** | Finish lossy JPEG conversions quickly. Files can be larger and lose more detail at the same quality setting. |

Fast uses Balanced for other formats and for lossless compression. Pullbox
limits parallel work according to CPU count, page size and available memory.
See the [benchmarks](https://github.com/Ikuu/pullbox/blob/main/PERFORMANCE.md#avif-encoding-presets)
for timings and file sizes.

Conversion, compression and page edits write a new CBZ, check the page
count and move the original to the Trash. The
[user guide](https://github.com/Ikuu/pullbox/blob/main/GUIDE.md) covers
recovery, library scans, metadata providers, story arcs and archive checks.

### Keyboard shortcuts

| Key | Action |
| --- | --- |
| `Ctrl+A` | Select all comics in view |
| `Ctrl+I` | Edit info for the selection |
| `Ctrl+F` | Search |
| `Escape` | Clear the search |
| `F5` | Refresh the selected folder or the whole library |
| `Space` or `R` | Toggle removal of the page under the pointer in Edit Pages or Tidy Up |
| `Delete` | Toggle removal of the selected pages in Edit Pages or Tidy Up |

## Privacy and storage

Pullbox scans and compresses your files locally. Online lookups and the
pull list contact the relevant metadata providers. Settings include any
API key and account passwords you enter. Pullbox writes them to a private
JSON file in plain text. Keep that file out of bug reports.

| Data | Default location on Linux |
| --- | --- |
| Library database | `~/.local/share/pullbox/library.db` |
| Window layout | `~/.local/share/pullbox/window.ron` |
| Settings | `~/.config/pullbox/settings.json` |
| Cover thumbnails | `~/.cache/pullbox/thumbnails/` |

Set `PULLBOX_DB` to use a different library database.

## Contributing

[Report a bug](https://github.com/Ikuu/pullbox/issues) or see the
[contributor guide](https://github.com/Ikuu/pullbox/blob/main/CONTRIBUTING.md)
for build, test and release instructions. Changes are listed in the
[changelog](https://github.com/Ikuu/pullbox/blob/main/CHANGELOG.md).

## Licence

Pullbox is released under the [MIT licence](LICENSE). Third-party components
keep their own licences. Open **Help → About Pullbox** for credits and
licence notices, or see `THIRD_PARTY_LICENSES.txt` in the release packages.
