# 09: Verse art, videos and the Verse of the Day

With a YouVersion app key in **Settings ▸ Bible sources**, the reader adds:

- `Notes | Images | Watch` tabs in the right-hand panel,
- the year's Verse of the Day calendar in the menu bar and under **Go ▸ Verse of the Day**, with that passage's art beside it,
- per-chapter image and video counts, verse marks and sidebar dots.

Without a key none of this appears: no requests, and the menu bar uses the built-in verse rotation. It is the same key the YouVersion Bibles use. Nothing from YouVersion is stored in this repository or shipped in the app.

## Where it comes from

| Setting | Source |
|---|---|
| App key only | The YouVersion Platform API, on your key |
| App key + **Bible API server** | Your own [bible-api](https://github.com/bryaneaton13/bible-api)-compatible server |

**From YouVersion**, requests are made only when needed:

- the calendar, once a day;
- a chapter's art list, when you open **Images** on it (kept for a week);
- the video catalog, when you first open **Watch** (kept for a week);
- thumbnails, only while the Images panel is open.

Counts and verse marks for a chapter appear once its list has been loaded. Whether art and videos are available depends on what YouVersion has licensed to your app key.

**From a server**, the app asks it for the calendar and for each chapter you open, sending your key as `X-YVP-App-Key`. The server answers from its cached copies when the key is its own, and sends trending flags too. The address must be `https://` (or `localhost`), redirects are not followed, and if the server refuses the key the app goes straight to YouVersion and says so in Settings.

## What is kept on disk

- Lists and the calendar: `~/Library/Application Support/BibleReader/cache/companion/`
- Thumbnails: `~/Library/Caches/BibleReader/art/`, following each response's `Cache-Control`, up to the size set in Settings ▸ Appearance.

**Load images ▸ Never** stops image downloads; cached thumbnails still show.

## Code

`bible-youversion/src/feed.rs` fetches, `bible-store/src/feeds.rs` parses, `app/src/companion.rs` holds the state and `app/src/companion_panel.rs` draws it. Tests use synthetic JSON and a local stand-in server. Never commit real API responses, image URLs, art or screenshots that show YouVersion art.
