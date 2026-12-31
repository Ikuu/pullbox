# Using Pullbox

See the [README](README.md) for installation, first steps and
[keyboard shortcuts](README.md#keyboard-shortcuts).

## Library folders and scans

Choose **File → Add Library Folder…** for each collection. Pullbox suggests
comics or manga based on the folder name. Right-click the folder to change
it later. Manga folders use manga lookups and right-to-left reading order.

Pullbox scans at launch and watches your library folders and their
subfolders while open. It waits for two quiet seconds after a change and
for any edits or Tidy Up to finish. Only new or changed files need reading
again. Hidden files and folders whose names start with `.` are skipped.
If a drive is offline, its comics stay in the library until it returns.

**Recently Added** shows the last 30 days by default. Change the period in
**Settings**. This view and **To Tidy** show pending refreshes and scan
progress. If a network drive doesn't report changes, press `F5` in either
view to refresh the library. Clicking the selected sidebar entry refreshes
it too.

Right-click a list header to choose columns. In the cover grid, badges
identify CBRs, uncompressed comics and missing tags. Toggle **Details**
to see a cover, credits and summary or an overview of the selection.
**Show in Library** takes you from a search or Recently Added to the
comic's folder.

## Tidy up new arrivals

Files that arrive after a folder's first scan appear in **To Tidy**.
Choose **Tidy Up All…** or **Tidy Up Selected…**. You can also start
**Tidy Up…** from the toolbar, the Comic menu or a comic's context menu.

Pick the steps you want in **File → Settings… → Tidy Up**. Pullbox skips
steps with nothing to do.

1. Convert CBR files to CBZ.
2. Review matches from ComicVine for comics or AniList for manga.
3. Review any empty fields Metron can fill in for comics.
4. Check each comic's details and make any corrections. Continuing saves
   your edits.
5. Review the pages marked for removal. **Mark as Bad** helps find matching
   pages in other comics. Double-click a page or point to it and press
   `Space` or `R` to toggle removal.
6. Compress eligible pages to AVIF using your chosen quality and preset.

You can skip a step or stop the job. Completed changes are kept. Comics
stay on To Tidy until all steps are complete. **Mark as Tidied** removes
the selection from the list without changing the files.

## Metadata and story arcs

**ComicVine** lets you narrow series by year or publisher. In Settings,
ignore publishers you never want to match. If a match has the wrong issue,
pick another from the series. Get a [ComicVine API key](https://comicvine.gamespot.com/api/)
for lookups and the comics pull list.

**AniList** supplies manga titles, credits, genres, tags, summary and
rating. Pullbox reads volumes and chapters from existing tags or file names
such as `v01`, `Vol. 3`, `c097` and `Chapter 12`. Check the numbers before
applying a match.

Right-click a manga folder and choose **Story Arcs…**. Select consecutive
files to form an arc or enter ranges such as `3-14` or `1-6, 8`. You can
specify volumes, chapters or both. Applying writes `StoryArc` and
`StoryArcNumber` to each file. To reuse the arcs on a different copy of
the series, export and import a JSON preset like this one.

```json
{
  "series": "Berserk",
  "arcs": [
    { "name": "Black Swordsman", "volumes": "1-3", "chapters": "" },
    { "name": "Golden Age", "volumes": "4-13", "chapters": "" }
  ]
}
```

## Follow a series

Open **Pull List** from the sidebar or View menu. The first time, Pullbox
suggests series with an issue from the last six months. Use **Choose Series…**
or right-click a series folder to follow it. Pick a library folder to
return to your comics.

The pull list checks again when opened if the last check was over 12 hours
ago. Use **Check Now** to refresh it sooner.

- **Comics** show gaps, issues since your latest and upcoming releases.
  Click a new or upcoming cover to open its ComicVine page. ComicVine
  rarely lists upcoming issues and doesn't report when a series ends.
  After three months without a new issue, Pullbox flags a possible ending.
  Adding a free [Metron](https://metron.cloud) account in Settings gives
  you series status and earlier announcements where available.
- **Manga** show chapters after your highest numbered chapter.
  [MangaUpdates](https://www.mangaupdates.com/) lists releases from
  scanlation groups and English publishers. It needs no account and can
  lag behind your library. AniList supplies the series status. Add your
  [Suwayomi](https://github.com/Suwayomi/Suwayomi-Server) address and login
  in Settings to include chapters from its sources and open a series in
  its web interface.

## Check a collection

Use the **Tools** menu for the whole library or right-click a folder to
check just that folder.

- **Check Series…** finds missing issues, duplicate issues and identical
  files. A trade can cover a gap. Pullbox reads the issues from “Collects …”
  in the summary or from the ranges you enter. Set **Format** in **Edit Info…**
  to `Annual` to keep annuals separate from regular issues, or `Omnibus` to
  count a collected edition as a trade.
- **Check Archives…** finds unreadable archives, empty or invalid pages,
  junk files and incorrect page counts. The full check reads every page.
  You can fix counts and remove junk such as `Thumbs.db`, `__MACOSX`,
  `.nfo` files and web shortcuts from the results.
- **Library Stats…** shows untagged comics, total size and space used by
  format, series and publisher. Compression savings are available for
  comics whose original sizes Pullbox recorded.

## Edit pages and compress archives

Right-click one CBZ and choose **Edit Pages…** to pick a cover, reorder
pages or remove pages. Pullbox updates the page list and count in
`ComicInfo.xml`. If another program changes the file during review, reopen
it and check the updated pages before saving.

**Compress to AVIF…** can convert JPEG, PNG, BMP and TIFF pages. Pullbox
leaves AVIF, WebP and GIF pages alone. It keeps the original if the AVIF
would be as large or larger, if encoding fails or if two pages would end
up with the same name.

For most books, start with [Balanced](README.md#avif-compression) at
quality 80. Lossless ignores the quality slider. It stores opaque
black-and-white pages as greyscale where possible, which helps especially
with PNGs. JPEGs are usually smaller in their original form.

## Problems and recovery

Click **⚠ problems** in the status bar to see which files a scan or job
couldn't process and why. If you quit during a job, Pullbox asks first
and finishes the current comic before stopping.

After a conversion, compression or page edit, you can recover the original
from the Trash. Copy it back to the comic's folder manually. For an in-place
replacement, Pullbox first keeps a backup beside the comic in a hidden
`.pullbox-backup-*` directory. Check there if the replacement was interrupted.

## Upgrading

Pullbox reads existing library and settings files automatically. The first
scan after upgrading from 0.8.0 refreshes timestamps at nanosecond precision
and can take longer. Thumbnails and page fingerprints may need regenerating.

Pullbox was previously called Comic Editor. On first launch, it moves your
library, settings and thumbnails from the old `comic-editor` folders.
The installer removes the old launcher entry.
