# 09: Personal Reading Companion & Daily Verse with Art

Personal-use companion features (`Notes | Images | Watch` inspector tabs, sidebar chapter dots, chapter header counts, quiet Verse-of-the-Day / trending flags, and the personal Verse-of-the-Day calendar with exact-passage art) are **strictly runtime-loaded from local files outside the repository**.

With no personal files present, Bible Reader behaves identically to a clean public build (the menu bar uses its built-in verse rotation, opens the passage without forcing the inspector open, and makes zero additional network calls).

## Daily verse with art (how it works)

- **Menu bar:** when `votd.json` (or `votd-YYYY.json`) is present in the personal data folder, the menu bar Verse of the Day reads today's passage (local calendar day-of-year, supporting single verses and verse ranges) from the calendar and renders the verse text from the app's own translations. Without a personal calendar (or on any missing day), it falls back to the built-in rotation unchanged.
- **Opening the daily verse:** clicking the Verse of the Day in the menu bar (or **Go ▸ Verse of the Day**) opens the passage with the entire verse range highlighted and, when `art.db` is present, opens the `Images` inspector beside it narrowed to library art for that exact passage (with an `All N` toggle to expand to the rest of the chapter). Days with no exact-passage art show a calm empty state.
- **Lazy art & date rollover:** no image request is made until the user opens the Verse of the Day (or the Images tab), and cached thumbnails are reused from `~/Library/Caches/BibleReader/art/`. While the app stays running in the menu bar across midnight or sleep/wake, a lightweight local-date check refreshes the menu bar entry automatically on date rollover.

## Where the app looks for personal files

At launch, Bible Reader checks these directories in order and loads whichever files are present (`art.db`, `videos.json`, `votd.json` / `votd-YYYY.json`, `trending.json` / `trending/*.json`):

1. `$BIBLE_READER_PERSONAL_DATA` (environment variable override)
2. `~/Library/Application Support/BibleReader/personal/` (recommended on macOS)
3. `<Bible Reader.app>/Contents/Resources/personal/` (only if built with `--with-personal`)
4. `data/build/personal/` (dev builds only, gitignored)

Cached CDN thumbnails live in `~/Library/Caches/BibleReader/art/` and follow each response's `Cache-Control` header with `ETag` revalidation.

---

## 1. Produce personal data on `mini1` (Linux)

All commands run offline from data already harvested on `mini1` (zero YouVersion API calls):

```sh
# 1. Export verse-art metadata from versescapes' local harvest (gitignored output)
cd ~/Documents/Dev/versescapes
python3 content/tools/export_reader_art.py
# -> exports/verse-art.jsonl

# 2. Import into art.db using bible-import
cd ~/Documents/Dev/bible-reader-desktop
cargo run --release -p bible-import -- \
  --verse-art ~/Documents/Dev/versescapes/exports/verse-art.jsonl \
  --out data/build/personal/art.db

# 3. Copy video catalog, VOTD calendar, and latest trending snapshot beside art.db
cp ~/Documents/Dev/yv-bibles/catalog/videos.json data/build/personal/videos.json
cp ~/Documents/Dev/yv-bibles/catalog/votd-2026.json data/build/personal/votd.json
cp "$(ls -1 ~/Documents/Dev/yv-bibles/catalog/trending/*.json | tail -1)" \
  data/build/personal/trending.json
```

---

## 2. Copy personal data to your Mac

Copy the generated `personal/` folder into Bible Reader's Application Support directory on the Mac (recommended — survives app rebuilds without putting personal files inside the `.app` bundle):

```sh
mkdir -p "$HOME/Library/Application Support/BibleReader/personal"
rsync -avz mini1:~/Documents/Dev/bible-reader-desktop/data/build/personal/ \
  "$HOME/Library/Application Support/BibleReader/personal/"
```

---

## 3. Build and install Bible Reader on the Mac

```sh
cd ~/Documents/Dev/bible-reader-desktop
git fetch origin
git checkout feature/daily-verse

# Standard build (reads ~/Library/Application Support/BibleReader/personal/ at runtime,
# keeps the .app bundle clean of any personal files):
scripts/bundle.sh --install
```

If you specifically want a self-contained personal `.app` bundle that embeds `personal/` inside `Contents/Resources/personal/`, pass the explicit opt-in flag:

```sh
scripts/bundle.sh --with-personal --personal-dir "$HOME/Library/Application Support/BibleReader/personal" --install
```

> **Public release safety:** Running `scripts/bundle.sh` (or `scripts/bundle.sh --install`) without `--with-personal` never bundles `personal/` files. Never commit anything inside `data/build/` or `personal/`.
