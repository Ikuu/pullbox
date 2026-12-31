# Changelog

What changed in each release. The release workflow publishes a version's
section as its GitHub release notes, followed by
`packaging/release-install.md`. Keep each entry on one line: GitHub shows
line breaks in release notes as they are.

## 0.16.1 – 2026-12-31

This release includes the new AVIF presets and two dependency fixes. [See all changes since 0.15.0](https://github.com/Ikuu/pullbox/compare/v0.15.0...v0.16.1).

### Additions
- Choose an AVIF preset in **Compress** or **Settings → Tidy Up**. **Balanced** is the new default. **Compact** keeps the previous compression effort. **Fast** saves more time on lossy JPEGs, but files can be larger and lose more detail at the same quality setting

### Changes
- Pullbox adjusts how many pages it encodes at once to leave room for other apps. It uses up to half the available logical CPUs (one to eight workers) and takes page size and available memory into account
- Lossless compression avoids decoding BMP and TIFF pages twice and spends less time writing temporary PNGs

### Bug Fixes
- Updated zbus to 5.19.2 and zvariant to 5.15.2 to address [RUSTSEC-2026-0740](https://rustsec.org/advisories/RUSTSEC-2026-0740.html) and [RUSTSEC-2026-0741](https://rustsec.org/advisories/RUSTSEC-2026-0741.html) in the desktop accessibility stack

## 0.16.0 – 2026-12-31

Tagged but unpublished. The AVIF changes are included in 0.16.1 with the dependency fixes above.

## 0.15.0 – 2026-12-29

### Additions
- Annuals and omnibuses are told apart from a series' issues by their Format tag. With Format set to Annual, a comic numbered 1 isn't taken for the series' #1 in Series Check or the Pull List, and is shown as Annual #1. With Omnibus, it counts as a collected edition. A series named as one, such as Batman Annual, keeps its own numbering
- Format in Edit Info has a list of common values to pick from, such as Annual, Omnibus and TPB. Anything else can still be typed

### Changes
- The first scan after updating reads every tagged comic again, once, to find its Format tag

### Bug Fixes
- Pressing Escape with a list open in Edit Info closes just the list, instead of the whole window and any unsaved changes

## 0.14.0 – 2026-12-29

### Additions
- Space or R removes or keeps the page pointed at, without clicking it first, in Tidy Up's bad pages step and Edit Pages. Pointing at one of several selected pages does all of them

### Bug Fixes
- Security: zbus, the library used to talk to the desktop's accessibility services, is updated for a known vulnerability (RUSTSEC-2026-0724)

## 0.13.0 – 2026-12-24

### Additions
- Bad Pages has a tab with the bad page list as a grid of pictures, each with how many comics it's in. Click one to see just those comics
- Removing bad pages shows its progress in the Bad Pages window, can be stopped there, and says what was done once it's finished

### Changes
- Bad Pages… in the Tools menu (was Find Bad Pages…) opens straight away with what's found in comics checked before, instead of checking the whole library each time. A button checks the rest, and can be stopped and carried on later. Find Bad Pages… on a folder still checks it straight away
- Comics that bad pages are removed from no longer have to be checked for them again
- The Bad Pages window keeps up with comics added to, renamed in and removed from the library while it's open
- Tidy Up shows a step's progress in the middle of its window

### Bug Fixes
- The pictures on the bad page list line up, instead of each being lower than the last
- Tidy Up's ComicVine and AniList steps fill its window, instead of leaving empty space below the buttons
- Comics checked for bad pages before 0.9.0 don't have to be read again if they haven't changed
- Comics whose bad pages couldn't be removed are listed again, instead of disappearing until the next check

## 0.12.1 – 2026-12-23

### Changes
- Converting, compressing, saving metadata and editing pages show how far they've got with each comic, in Tidy Up and the status bar, not just how many comics are done. Saving to a network drive counts what has actually been sent

## 0.12.0 – 2026-12-23

### Additions
- ComicVine look-ups have an Issue menu listing the series' issues, to choose another when the wrong one was matched. Hover over an issue for its cover

### Bug Fixes
- Clicking a series on ComicVine for a comic with no issue number, such as a trade named `v03`, asks which issue it is instead of using the first one

## 0.11.0 – 2026-12-22

### Changes
- Opening Compress or Tidy Up with thousands of comics selected no longer freezes the window: with 20,000 selected, Compress went from 11.5 seconds to a few milliseconds
- Edit Info and Tidy Up's Check Details step read comics in the background, showing progress if it takes a while. Edit Info can be cancelled while it reads
- BMP and TIFF pages can be compressed to AVIF
- When none of a comic's pages can be compressed, the error says why
- Comics are unpacked in `/var/tmp` on Linux rather than `/tmp`, which is often held in memory. Set `TMPDIR` to use somewhere else
- Requests to ComicVine, AniList, Metron and MangaUpdates keep to each service's rate limit across the whole app, not just within each window
- Building from source needs Rust 1.95, which Cargo now checks

### Bug Fixes
- Security: a CBZ containing links or unsafe paths is refused when it's unpacked, as a crafted one could create links to files outside its folder. The zip, SQLite, TLS and other libraries with known vulnerabilities are updated
- A library folder that's suddenly empty, such as an unmounted drive, keeps its comics and their data instead of removing them, and is checked again until they're back
- A settings file that can't be read no longer resets everything: the settings that are valid are kept, and the old file is saved as `settings.json.bak`
- Stopping Tidy Up during a step's last comic stops it, instead of carrying on to the next step
- A file name that isn't valid UTF-8 is reported instead of stopping the whole scan
- ComicInfo.xml files in UTF-16, Latin-1 or Windows-1252 are read properly
- Pages ending in `.tiff` count as pages. Comics already in the library keep their old page count until the file changes
- The Series Check no longer counts millions of missing issues when an issue number is really a date
- Automatic scans warn about a problem once, instead of every time
- An unexpected error in a background task is reported, instead of leaving the window waiting

## 0.10.0 – 2026-12-16

### Additions
- Pullbox watches library folders for new downloads and refreshes automatically once changes settle
- Recently Added and To Tidy show pending refreshes and scan progress. An empty To Tidy waits until the scan finishes before saying “All tidy”

## 0.9.0 – 2026-12-15

### Changes
- Search reuses indexed text and narrows previous results as you type. Natural sorting avoids temporary strings for issue numbers
- In-place edits reuse the updated records. Scans and edits run one at a time
- Save settings in the background and finish pending saves on exit
- Limit compression to four encoders and prioritise recent cover requests
- Track file changes at finer precision. The first scan after upgrading may take longer

### Bug Fixes
- Keep both pages when different source images would share an AVIF filename
- Verify page counts before replacing archives, stop if directory traversal fails and restore the original if moving the backup to Trash fails
- Reject outdated page edits when the file size or modification time has changed
- Preserve XML namespaces, repeated field attributes and extra page metadata when editing ComicInfo.xml
- Keep metadata for other library folders that differ only in case or overlap a removed folder
- Save related library changes together and report unexpected worker exits

## 0.8.0 – 2026-12-09

### Additions
- Tidy Up has a Check Details step after the look-ups: each comic's details are shown as they now are, one comic at a time, to correct by hand before carrying on. It can be turned off in Settings
- Tidy Up's bad pages step shows every comic's pages to look through yourself. Pages that look like ones on the bad page list start marked to be removed; double-click any page to remove or keep it, and Mark as Bad adds a page to the list and finds it in the other comics too
- To Tidy is a page of its own: the covers of the comics waiting to be tidied, what they need, and Tidy Up All…, Tidy Up Selected… and Mark as Tidied at the top

### Changes
- Tidy Up runs in one window, with its steps listed down the side along with what each did, instead of opening and closing a window for each step. It ends with a summary of what was done
- Tidy Up only has a Convert step when there are CBRs, and only a Compress step when there's something uncompressed

### Bug Fixes
- Tidy Up's bad pages step no longer disappears before you can check the pages it found
- Field names such as Barcode in Tidy Up's Metron step no longer wrap one letter per line
- The status bar's "selected" count only counts comics that are shown

## 0.7.1 – 2026-12-05

### Additions
- Choose which MangaUpdates series a manga follows: following a manga opens a search of MangaUpdates showing each result's cover, title, year and type, or leave it to match by name. Right-click a manga on the pull list to choose again, and its card says which series it follows

### Changes
- The pull list no longer shows final order cutoffs ("order by")

## 0.7.0 – 2026-12-05

### Additions
- Tidy Up (toolbar, Comic menu or right-click): takes comics through converting CBRs to CBZ, looking them up on ComicVine (or manga on AniList), filling empty fields from Metron, removing bad pages and compressing to AVIF. Look-up matches, Metron's changes and the bad pages found are shown to check before anything is written, and each step can be skipped or the tidy-up stopped
- To Tidy in the sidebar: comics that turn up in a library folder after its first scan are listed until they've been tidied up, with Tidy Up All… to do them all. Comics already in a folder when you add it, and everything in the library before this update, aren't listed. Mark as Tidied takes comics off the list without changing them
- Settings has a Tidy Up section to turn each step on or off and set the compression quality it uses
- Find Bad Pages (Tools menu, or right-click a folder): pages marked as bad in the page editor, such as scanner credits and adverts, are found in other comics even when re-encoded or resized, and can be removed. Every page found starts ticked; untick one that isn't really bad to keep it
- Follow manga on the pull list, from Choose Series or by right-clicking a series' folder (which also works for comics). New chapters come from MangaUpdates and status from AniList, and an optional Suwayomi server (Settings) adds the chapters on its sources. A manga's new chapters show as one card, opening it in Suwayomi or on MangaUpdates
- Fill Empty Fields from Metron (right-click menu and Comic menu): looks each comic up and lists the age rating, imprint, genre, format, barcode and, for a finished series, issue count Metron would fill in, next to what the comic has now. Empty fields start ticked and ones with a different value unticked, and nothing is written until Apply
- The Series Check can look its comics up on Metron: which issues each trade reprints, and whether each series has ended, so issues after your last one in a completed or cancelled series count as missing. Results are kept, so a stopped lookup carries on later
- The pull list shows announced issues' final order cutoffs and prices from Metron

### Changes
- The pull list opens in the main window in place of the comics rather than as a pop-up, and a check carries on while the library is shown. New and upcoming issues each get a cover card linking to ComicVine, and a followed series' card lists every new, upcoming and missing issue, not just the newest and the next
- The menu bar is split into File, Comic, View, Tools and Help menus
- A scan's status line says how many new comics it put on To Tidy
- The Settings window scrolls when it's taller than the screen

## 0.6.0 – 2026-12-05

### Additions
- Metron for the pull list: add a free Metron account in Settings to see whether each followed series is ongoing, completed, cancelled or on hiatus, the next issue announced ("Next: #27, 6 Jan 2027"), and new issues ComicVine hasn't listed yet. Series are matched to Metron by their ComicVine ID

### Changes
- A followed series with nothing new or announced for three months says "Nothing new since …" and, without Metron to say otherwise, that it may have ended

## 0.5.4 – 2026-12-04

### Changes
- The pull list shows the series you follow as covers: your newest issue, or the newest one out from ComicVine if you don't have it yet, with a badge counting new issues. Click a cover to show the series' newest comic in the library
- The pull list checks your series again the first time it's opened after updating, to fetch their covers

## 0.5.3 – 2026-12-04

### Changes
- The pull list lists every series you follow under Following, with where you're up to: up to date with the newest issue and when it came out, how many new issues you're behind, or not checked yet. Before, series with nothing new were only counted

## 0.5.2 – 2026-12-04

### Bug Fixes
- Fixed the pull list listing a series once for each value of its Volume tag, such as one entry per collected edition. Series are now followed by name, and ones already followed more than once are merged. An older run with the same name no longer counts as owning a new run's issues, as issues are matched by number and cover date

## 0.5.1 – 2026-12-04

### Changes
- Choosing pull list series: the list is split into series with an issue from the last six months and older ones, each under a heading and sorted by name, and Tick All and Untick All tick or untick every series shown (only those matching the filter, if there is one)
- "Already compressed" now says why: comics whose pages are all AVIF, WebP or GIF aren't re-encoded. The Compress dialog says the same when you hover over the skipped count, and no longer suggests lossless greyscale shrinks JPEG pages

### Bug Fixes
- Fixed series names starting with a lowercase letter, such as w0rldtr33, being listed after every other series when choosing pull list series

## 0.5.0 – 2026-12-04

### Additions
- Pull list (Pull List in the sidebar or File menu): follow the series you're reading and see which of their issues on ComicVine you don't have yet: new ones since your latest, ones coming soon, and gaps in your run, each linked to its ComicVine page. The first time, series with an issue from the last six months are offered. It checks again when opened if the last check was over 12 hours ago, and the sidebar shows how many issues are new
- Page editor (right-click a comic → Edit Pages…): see a comic's pages, remove some (scanner credits, adverts), choose the cover and drag pages into a new order. ComicInfo.xml's page count and page list are kept in step, and the original goes to the Trash
- Check Archives (File menu, or right-click a folder): finds comics that can't be read, empty pages, pages that aren't images, junk files (Thumbs.db, __MACOSX, .nfo, web links) and wrong page counts. Junk and page counts can be fixed from the window, and bad pages opened in the page editor. A full check also reads every page to find damage anywhere in a file

### Changes
- Lossless AVIF compression stores black-and-white pages as greyscale, under half the size it was. This mostly helps pages stored as PNG: JPEG pages are still smaller as they are
- macOS resource-fork files (__MACOSX) no longer count as pages, so some comics show a smaller, correct page count after the next scan

## 0.4.3 – 2026-11-15

### Changes
- Folders now open sorted by volume, then issue number; All Comics still sorts by series and Recently Added by newest first
- The ComicVine and AniList dialogs are no longer stretched to the full window height, so the series list stays a manageable size

### Bug Fixes
- Fixed missing or misplaced loading indicators in the ComicVine and AniList dialogs: each comic, the series results and the match preview now show a spinner while loading
- Fixed the ComicVine and AniList dialogs resizing while a match loads after picking a series

## 0.4.2 – 2026-11-08

### Bug Fixes
- Fixed ComicVine lookups missing series with common names, such as Batman (2025), which could also match a comic to the wrong series
- Fixed ComicVine lookups searching for names like "Batman Volume 01 Issue" when a comic's series came from a file name with "Volume 01" or "Issue" in it
- Fixed ComicVine lookups dropping a lone "V" from series names read from file names, such as V for Vendetta

## 0.4.1 – 2026-10-28

### Changes
- Comic Editor is now called Pullbox. The library, settings and thumbnails are moved to their new folders on first launch, and installing removes the old launcher entry. The `COMIC_EDITOR_DB` environment variable is now `PULLBOX_DB`

## 0.4.0 – 2026-10-28

### Additions
- Manga libraries: when you add a library folder, say whether it holds comics or manga (it guesses from the folder's name). Right-click a library folder to change it later. Manga folders get their own icon, and editing an untagged comic in one offers to mark it as right-to-left manga
- AniList lookup for manga: comics in manga folders are looked up on AniList instead of ComicVine, with no API key needed. It fills in the series and its other title, story and art credits, genres, tags, summary, rating, reading direction and volume or chapter count. Volume and chapter numbers come from the file's tags or name and can be corrected before applying
- Story arcs (right-click a folder in a manga library → Story Arcs…): split each series into named arcs by selecting a run of files or typing the volumes and chapters each arc spans ("3-14", "1-6, 8"). Writes StoryArc and StoryArcNumber, and arcs can be exported to and imported from a preset file
- The search box also finds comics by story arc
- ComicVine lookup: filter the series found by start year or publisher
- ComicVine lookup: ignore publishers, such as those of foreign-language editions, from a result's right-click menu or the Ignored Publishers menu. Their series are hidden from the results and skipped when matching automatically
- Show in Library in a comic's right-click menu, to go from Recently Added, All Comics or a search to the comic in its folder

### Changes
- ComicVine series results are listed newest first, in a taller list
- Showing a comic in its folder, from Show in Library or Check Series, expands the folder tree to that folder and scrolls to it
- The first scan after updating re-reads every comic once, to record its story arc

### Bug Fixes
- Fixed ComicVine and AniList lookups showing the previous search's results while a new search runs
- Fixed long titles and credit lists in a lookup's match preview stretching the window past its edge
- Fixed list rows and folders still moving slightly when hovered, nudging their text and the rows below
- Fixed labels in the details pane wrapping into a narrow column

## 0.3.0 – 2026-10-24

### Additions
- An AppImage download that includes unrar, avifenc and everything else it needs, so nothing has to be installed first
- Series check (File → Check Series, or right-click a folder): lists missing issues, issues you have more than once and identical files. Trades count for the issues they collect, read from "Collects …" in their summary or entered by you
- Library stats (File → Library Stats, or right-click a folder): total size, space saved by compression, how much is tagged, and size by format, series and publisher
- Details pane showing the selected comic's cover, facts, credits and summary, or a summary of a multiple selection. Toggle it with the Details button
- Help → About Comic Editor: version, licence, the external tools in use and the projects the app is built on, with their full licences
- Toolbar buttons for Edit Info, Look Up, Convert and Compress
- Right-click the list header to choose which columns are shown
- Issue number and CBR, Uncompressed and Untagged badges on grid covers
- Notifications when jobs finish or something goes wrong
- Ctrl+F focuses the search box; Escape clears it

### Changes
- Follows the KDE colour scheme, font and icon theme, and restyles itself when they change. Elsewhere it uses Breeze Dark colours and the system font
- Include subfolders moved to the folder sidebar
- Taller list rows and a clearer list header; dimmer comic counts in the folder tree
- The progress bar's label stays readable over the bar, and a spinner shows while a scan is still counting comics
- Comic Editor is now MIT licensed, and release downloads include the licences of everything built into it

### Bug Fixes
- Fixed list rows, folders and tabs shifting by a couple of pixels when hovered
- Fixed the Library Stats and Check Series windows having an oversized title bar
