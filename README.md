# Vidocq

Vidocq is a native Windows desktop tool for checking public profiles by username.

## Quick start

1. Open Vidocq.exe.
2. Type a username and press Enter. A pasted profile link works too.
3. Read the results. "Found" means an account with that name exists. It does not prove who owns it.

Everything is saved by itself under **History**, only on this computer (`%LOCALAPPDATA%\Vidocq\history.sqlite`). A few extra pages are under **More tools**. Pages for developers and for special record files stay hidden until you tick **Show expert pages** in Settings.

## Reading results

Each match shows what the profile says about itself, such as a picture, name, bio, location, join date and links, plus when it was found (UTC). The account holder writes these, so they are leads, not proof.

- **Couldn't check** lists every site that gave no usable answer and why. This is different from "not there": an account may still exist. **Try these again** repeats only the checks that could give a different answer.
- **Confirmed by a link from another account** means that another match that is not hidden links to this account or names it, or that you opened it from such a link; it can still be a friend or a sponsor. **Found by username** means that only the name led to it, so it can be a stranger with the same one.
- **Same person as another account here?** shows a strong sign, a weak sign or no signs for each match, with the reasons. Only two accounts that link to each other count as strong, because that takes access to both. The same picture, website, name or bio, or a link in one direction, is weak: anyone can copy or link those. No sign is proof. Pictures are compared as images, resized copies included. In **Person graph → Faces**, face matching runs locally on your own saved pictures. The first scan downloads the models and Windows runtime.
- **How these accounts connect** lists which account led to which.
- **This profile mentions** offers what a profile names: accounts on supported sites (links, but also "ig: name" or @name in the bio), other @names, websites and email addresses. One click opens the right lookup. Nothing is followed automatically.
- **Links on** lists the links that a matched account shows on its other pages, under the page each one is on: the panels and video descriptions of a Twitch channel, the chat commands of a StreamElements channel, and the About page and latest video descriptions of a YouTube channel. Vidocq asks Twitch, StreamElements or YouTube for these pages when it finds an account there. A link on several pages is listed once, under the first. Accounts on supported sites also appear under **This profile mentions**; point at the button to see the page. A link can lead to a friend or a sponsor, so these are leads, not proof.
- **Build person** makes one entry under People from all matches that are not hidden and the accounts they mention. It first shows how many there are, and checks nothing. Mentioned accounts can belong to somebody else, so look through the list afterwards.
- **Save pictures** saves the profile picture of every match that is not hidden, in the largest public size Vidocq knows how to ask for. They go to `%LOCALAPPDATA%\Vidocq\pictures`, in a folder for each site and username. `manifest.json` next to each picture says where it came from, when it was saved (UTC) and its SHA-256 fingerprint. Press it again later and only new, changed and larger pictures are written; they replace the old one.
- **Save old pictures** looks for earlier profile pictures of every match that is not hidden, in the copies that the [Wayback Machine](https://web.archive.org/) kept of the profile. The profile links are sent to web.archive.org. Vidocq opens up to 30 copies of each profile, at most one per month, slowly, so that the archive doesn't turn it away. Pictures that look different from the one from **Save pictures** and from each other go to `%LOCALAPPDATA%\Vidocq\pictures\_old`, in a folder for each site and username. A file is named after the day of the page copy that showed it, which is not the day it was put online. The archive can hand out a picture that it kept on another day than the page; `manifest.json` has the addresses of both. Many profiles were never copied, or their copies name no picture. Some name a general picture of the site instead, so look through what was saved.
- **On the web** lists pages that show the username, such as forums and comments, found by the search engines. They are saved with the search.
- **Labels and notes** save by themselves. **Hide** keeps a match out of the list, reports and exports without erasing it.
- **Search again and compare** runs the same search again, keeps your notes and lists new, gone and changed accounts. An account is only called gone when the site says so, never because a check failed. When an account is gone and a new one on the same site has the same account ID, it is shown as renamed. This needs both usernames in the search, and a site that shows account IDs. **Watch this search** next to it keeps the search on the [watch list](#watch-list).
- **Followers, following, posts and likes** are shown and saved when the site gives these numbers. "Posts" also stands for videos, stories or, on GitHub, public repositories. **Search again and compare** says how they changed. When a profile had at least three posts and now has none, it also says "Content looks wiped". The posts may be deleted or only hidden. A number that is missing in one of the two searches is never called a change.
- **Save proof** saves exactly what the site answered when the account was found. Vidocq keeps its SHA-256 fingerprint and refuses to save a copy that no longer matches it. The report lists the fingerprint too, so keep a report somewhere else if you may need to show later that nothing was changed.
- **Save report** makes one web page with the matches, notes, times and failed checks. It loads nothing from the internet. **Save as…** writes spreadsheets or raw data; formula-like cells are escaped.
- **Export dossier** on a person's page makes a client-ready web page: identity details, accounts, findings and saved pictures, with sources, times and Confirmed, Found or Inferred labels.
- **Hide before sharing** on a person's page redacts **Export dossier** and **Save report**: the name becomes Subject, handles become Account 1, Account 2 and so on, and you can also black out faces, notes, local paths and web links. The saved data is unchanged.

Matches appear while the search is still running. If you stop it, finished checks are kept and the rest are listed as not checked.

## Cases

A case is a folder for searches that belong together, with its own notes. Make one on the History page, then choose it on the Search page or next to any saved search. A case can be saved as one report. Deleting a case keeps its searches.

## Test all sites

Asks every site about an account that should exist and a made-up one, then shows which sites work, which are broken and which gave no answer. Broken sites can be left out of your searches with one button. Nothing is removed from the app.

## Backup

On the History page, open Backup to save a copy of everything or bring one back. Before a backup replaces your history, the current history is saved next to it. Vidocq validates the backup first and replaces everything in one step. Earlier releases can still open the history file after going back to an older version, but they ignore cases, saved proof and failed checks, and restoring a backup with them drops cases.

Instagram is checked directly against its public profile page. A match requires metadata for the exact username. Login walls and pages without enough evidence are reported as unavailable or indeterminate.

## Copy log

Settings has a **Copy log** button, and so does CleanSweep while it scans. It copies what Vidocq did, step by step: pages opened, sites that gave no answer and why, browser windows, slow files, and moments when the window froze. Paste it where you ask for help. The log is `%LOCALAPPDATA%\Vidocq\log.txt`, never leaves your computer by itself, and starts over with its newest lines at 2 MB. Who or what you looked up is left out. Names of photos and videos that took long are in it.

## App health

Open App health under More tools to check Sherlock startup, native engine availability, the local history connection, and the latest search's network outcomes. The page samples CPU and resident memory for Vidocq and its child processes once per second. Peak memory sums process resident working sets and may count shared pages more than once. New benchmarks record peak resource use; the latest local report is summarized there.

Save report writes a local JSON file for a developer. It contains aggregate network outcomes, engine readiness, resource measurements and history connection status. Search queries, profile URLs, raw engine responses, report paths and answer-key contents are excluded.

## Updating Vidocq

Vidocq looks for a new version when it starts and every six hours. When there is one, a line at the top of the window says so. **Update now** downloads it, closes Vidocq, replaces the file and opens it again. Searches and notes stay. **Later** hides the line until the next start or the next check you ask for.

Settings has the same button, what's new, and **Check for updates automatically**, which can be switched off. **Go back to an older version** is there too, for when an update broke something; it switches automatic checks off so Vidocq does not offer the version you just left.

Checking contacts `api.github.com` and sends nothing about your searches. Every download is compared with the SHA-256 published in the release. Before an update, the current version and a copy of the search history are saved in a `Vidocq-rollback` folder beside the EXE, so the EXE must be in a folder you can write to. If the new version does not start, the old one is put back.

## Releasing a new version

1. Merge the change into `main`. It must have a new version number in `crates/vidocq-app/Cargo.toml` and a description in `docs/releases`, for example `docs/releases/v0.38.0.md`.
2. Open [Release Vidocq](https://github.com/allen1versonfr/vidocq/actions/workflows/release.yml), press **Run workflow**, then the green **Run workflow** button.
3. Wait for the green tick. GitHub tests and builds Vidocq, then publishes it. If anything fails, nothing is published and the red line says why.

## Weekly site check

Websites change, and then a check can stop working. Every Monday GitHub tests all sites of the Rust engine with an account that exists and a made-up one, and tests again on Tuesday. A site that gives wrong answers on both days is listed as broken in the issue "Weekly site check", and a comment says so. Sites that turn GitHub's computers away are listed as "can't tell". To test right away, open [Weekly site check](https://github.com/allen1versonfr/vidocq/actions/workflows/site-check.yml) and press **Run workflow**. On your own computer, use **Test all sites** in Vidocq.

## Build and test

Use 64-bit Windows with Rust (MSVC), the Visual Studio C++ build tools, PowerShell 7, and Python 3.12. Run the following from the repository root.

    cargo test --workspace --locked
    pwsh -File scripts/package-windows.ps1

The package script builds a standalone executable with the pinned Sherlock worker and writes it and its SHA-256 digest to dist. Run the desktop smoke test from an interactive Windows session.

    python scripts/smoke-windows.py dist/Vidocq.exe

Sherlock is asked about 326 sites, adult ones included. 155 others were removed because they answered wrongly or are rarely useful, see [docs/REMOVED_SITES.md](docs/REMOVED_SITES.md).

Site checks use up to five seconds to connect and twelve seconds of read inactivity. Smaller search timeout settings take precedence. Sherlock records blocked and rate-limited sites without retries. Sherlock checks redirected successes against the original profile request; unrelated destinations and search pages are reported as indeterminate, and login redirects are blocked. Benchmark reports include per-site elapsed times and the transport policy.

An optional local site calibration file records the results of three independent synthetic control handles checked against the same Sherlock catalog. Sites claiming all three controls are treated as indeterminate when they subsequently claim a profile match. This is a conservative reliability judgment from the controls, so a real match can also be withheld. Choose the calibration JSON file on Search, under More options with Sherlock selected, to enable it. Calibration files stay local, and benchmark reports record the calibration digest.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-calibrated "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/calibrated.json" "C:/private/site-calibration.json"'

## Accuracy scores

Tick Show expert pages in Settings, open Accuracy scores under Expert pages and enter a local folder containing saved benchmark JSON reports, then select Load reports. You can also open the dashboard directly.

    .\Vidocq.exe --reports "C:/private/benchmarks"

Select a run to see overall and exact-handle recall, benchmark precision, and case timeouts. The summary shows percentage-point changes from the preceding comparable run. The selectable trend uses runs with the same dataset checksum, active tiers, and request timeout. Runs are ordered by file modification time. Skipped cases are excluded from the timeout rate. Older reports can omit unfinished-check counts.

## Offline tests

Tick Show expert pages in Settings, then choose Offline tests under Expert pages. The page has four modes: Document check, Synthetic comparison, Regression tests and Response review. Document check and Response review automatically validate the file selected using Choose file. Synthetic comparison has a one-click sample and a Save example JSON files action; select both fictional files and choose Compare selected JSON files. The production scoring function evaluates supplied synthetic observations entirely offline. Regression tests runs all seven local fixture suites. Each mode retains its own result and offers Save new JSON report or Copy JSON summary. The example files are also in `crates/vidocq-app/fixtures`; use `fixture-` platform and username identifiers and `fictional-` or `fixture-` case IDs.

### Synthetic result feedback

Run a synthetic comparison and use Review synthetic observations to label each observed fixture identifier Correct, Incorrect, Uncertain or Unreviewed. Reviews are saved immediately to the local `Vidocq/fixture-feedback.sqlite` database under `LOCALAPPDATA`, keyed by the answer-key fingerprint and fictional observation. Reopen the same comparison after restarting the app to see previous reviews. New runs using the same answer key show how many previously flagged incorrect observations are still present or are absent. Use Export local review feedback to save the judgments as a new JSON file for offline regression review. Benchmark scores still use the fixed answer key; review annotations are independent. The separate feedback database is retained during executable updates.

## Native engine

The native Rust engine is the default and is called Vidocq in the app. It checks 111 services without starting a Python worker. They are listed in `crates/vidocq-app/src/sites.json`; a service with a structured API can usually be added there without writing code. Every entry names a public account in `known` for Test all sites. Native requests have a twelve-second total timeout cap and a five-second connection cap. Exact account identifiers are checked against public response evidence; a match is evidence of a profile at that identifier, not ownership by a particular person.

- Public APIs: GitHub, GitLab, Hacker News, Codeberg, Gitea, DEV Community, Wikipedia, Bluesky (a plain name is completed to `name.bsky.social`; full handles such as `example.test` work too), six Mastodon servers, Keybase, Lichess, Chess.com, RubyGems, crates.io, Hugging Face, Codeforces, Gravatar, Scratch, Minecraft, Duolingo, Launchpad, Lobsters, Monkeytype, Codewars, Lemmy (lemmy.world), Mixcloud, Dailymotion, Wattpad, Kick, Substack, Archive.org, Reddit, Revolut, eToro, StreamElements, Streamlabs, DonationAlerts, Zhihu (it does not say when a name is free), GETTR, Boosty, TwitCasting, BitChute, Steemit, FACEIT (exact capital letters), Game Jolt, Habbo.es, BandLab, stats.fm, iNaturalist and Vivino.
- Public profile pages: Instagram, TikTok, YouTube, Twitch, Spotify (exact profile ID), Telegram (people, channels and groups), Pinterest, Linktree, Venmo, Snapchat, Threads, LinkedIn, PayPal.Me, Tinder, LINE (official accounts), OK.ru, Neocities, Bio Site, Bio Link, mssg.me, Peerlist, Codementor, Zomato and VSCO (experimental, see "Sites that block the check"; authentication walls or weak metadata give unavailable or indeterminate results).
- Public feeds: Letterboxd and Medium.
- Official APIs requiring locally configured credentials: X (`VIDOCQ_X_BEARER_TOKEN`), Last.fm (`VIDOCQ_LASTFM_API_KEY`), and Steam (`VIDOCQ_STEAM_API_KEY`). Set these environment variables before launching Vidocq. Missing credentials yield `authentication_required` without making a request. Credentials are never included in the check results.

When a site reports a match, the engine also asks it about a random made-up username. If the site claims that name exists too, its matches are listed under Couldn't check instead. This happens during each search and needs no calibration file.

Each site is asked one question at a time. If a site asks for a pause of up to 20 seconds, the engine waits that long and tries once more. For a longer pause it stops asking that site and shows how long to wait.

Platform support depends on the availability of public evidence and service APIs. The engine does not circumvent login walls or challenges.

Use the same dataset and pinned checksum for both benchmark runs. Pick separate local report paths.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/sherlock.json"'
    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-native "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/native.json"'

Compare both reports in Accuracy scores. Recall uses the same fixed answer key for each engine. Duration depends on how many platform checks an engine attempts. The native API checks use the [GitHub user endpoint](https://docs.github.com/en/rest/users/users#get-a-user), [GitLab Users API](https://docs.gitlab.com/api/users/), and [Hacker News user API](https://github.com/HackerNews/API#users). Hacker News exposes users with public activity.

### Supported information documents

In Offline tests, choose Document check and select a local file with a `records` array. The validator checks record structure, explicit starting identifiers, account-row syntax and duplicates. It generates aggregate counts and a SHA-256 of the original file with no network calls. The JSON report can be saved locally. Run the separate fictional account replay or regression fixtures to evaluate matching and validation logic.

### Native response validation and saved evidence

Native Rust requires stable account IDs from structured APIs where available and consistent profile metadata across duplicate fields. HTTP challenges, unexpected media types and rate limits are distinguished from positive results. The implementation uses ideas documented in [Maigret’s detector development guide](https://github.com/soxoj/maigret/blob/main/CONTRIBUTING.md) and [SpiderFoot’s event/module template](https://github.com/smicallef/spiderfoot/blob/master/modules/sfp_template.py). No third-party engine code or expanded site catalogs are bundled.

In Offline tests, choose Response review to inspect a single supplied response artifact without network access. Use the included fictional sample or supply JSON in this shape:

    {"platform":"GitHub","username":"fixture-account","source_url":"https://api.github.com/users/fixture-account","http_status":200,"content_type":"application/json","body":"{\"login\":\"fixture-account\",\"id\":123}"}

The source URL must match the native endpoint exactly (omit credential parameters). The summary records the source, HTTP status, classification and SHA-256 of the body; ownership requires independent evidence. The offline fixture evaluates positive responses, conflicting identity evidence, malformed or misleading responses, rate limits and challenges.

Four additional response formats are available in the offline reviewer: YouTube channel (exact channel ID), Stack Overflow (supplied numeric user ID), GitHub organization (organization type and stable ID), and Mastodon instance (server domain and instance metadata). Supply the exact source and captured JSON using `identifier` in place of `username`. The reviewer validates source binding and rejects credentials, ambiguous results, unexpected media types and error envelopes. These adapters do not send requests or join the username search catalog. The [YouTube channel resource](https://developers.google.com/youtube/data/reference/rest/v3/channels), [Stack Exchange user API](https://api.stackexchange.com/docs/users-by-ids), [GitHub organization API](https://docs.github.com/en/rest/orgs/orgs), and [Mastodon instance entity](https://docs.joinmastodon.org/entities/Instance/) document the accepted response structure.

The offline regression page includes 24 additional provider scenarios covering correct response evidence, wrong identifiers, mixed error envelopes, incorrect media type, rate limits and unavailable services.

## Supplemental API engine

Choose Vidocq extra lookup under More options to check supplied exact usernames using structured public account endpoints for Codeberg, Gitea, DEV Community and English Wikipedia. A match requires a returned account identifier and the expected username. Authentication-required, ambiguous and rate-limited responses are retained as unavailable or indeterminate checks. Account matches remain unverified identity leads.

The service documentation includes the [Gitea user endpoint](https://docs.gitea.com/api/1.27/operations/user-get/), [Forgejo API](https://forgejo.org/docs/latest/user/api/usage/), [DEV user endpoint](https://developers.forem.com/api/v0) and [MediaWiki user list API](https://www.mediawiki.org/wiki/API:Users).

Use the same private answer key and a new local report path.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-supplemental "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/supplemental.json"'

## Username variants

Tick Also try similar spellings under More options on the Search page to search up to four conservative candidates per input. Try more spellings is a separate experimental option, capped at fourteen. Its rules normalize digit and case boundaries, trim repeated characters and edge punctuation, derive abbreviated handles from existing alphabetic tokens, and combine numeric suffix removal with separator normalization. It never uses expected benchmark labels. Results indicate whether the username was supplied or generated and record the source seed in JSON. Sherlock variant searches require a platform selection to limit network requests.

For Native Rust and Supplemental API, an additional optional single-edit mode permits up to twenty-four candidates using character omissions and adjacent swaps. It can substantially increase unrelated matches, so it is experimental and disabled by default. Benchmark it separately with `benchmark-native-typo-variants` or `benchmark-supplemental-typo-variants`.

Run the private evaluation with both exact-handle and handle-variant tiers enabled using the native engine.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-native-variants "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/variants.json"'

Use benchmark-variants for a conservative full-catalog Sherlock evaluation, or benchmark-native-expanded-variants to evaluate the wider native experimental candidate rules separately. Reports record the variant policy. The fixed benchmark denominator is unchanged. New reports provide recall for each tier as well as combined active recall. Compare exact-handle recall across modes independently of the active-tier denominator.

## Engine evaluation

Choose sites with the checkboxes under More options. The text field filters visible checkboxes; Tick all and Untick all act on the whole list.

For comparison, run the exact same private benchmark with Sherlock and Native Rust, using independent report names. Then compare the two reports with the local CLI:

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'compare-benchmarks "C:/private/sherlock.json" "C:/private/native.json" "C:/private/comparison.json"'

The comparison rejects different answer-key checksums, active tiers, request timeouts, and planned inputs. It reports aggregate results, common-platform agreement, runtime, and sampled resource peaks. The Benchmarks page also shows a same-version engine comparison when both reports are available; version trends stay grouped by engine family. CI runs deterministic Rust and Python regressions and builds and smoke-tests the standalone Windows executable.

## Private accuracy benchmark

Pin the SHA-256 digest of the authorized source file once. Keep the source file, digest, and reports outside the checkout.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/baseline.json"'

The digest file begins with the 64-character SHA-256 value. The runner validates the file before any discovery requests and refuses to overwrite reports. The discovery request contains only exact usernames from seed accounts and generic search settings. The report records worker-observed usernames, HTTP outcomes, and why each confirmed target was missed. Site checks are processed as they finish. If the scan reaches its deadline, completed checks remain in the results and the report records the number of unfinished checks. These details are sensitive. Keep it local. Unlabeled discoveries count as unexpected for the precision calculation. Cases without seed usernames are scored against the fixed denominator and recorded as skipped.

For a separate expanded-input experiment, an optional fifth argument points to a local supplemental seed manifest. Include only independently supplied authorized accounts, with platform, username and provenance, and the corresponding existing case ID.

    {"cases":[{"id":"synthetic-case","seed_accounts":[{"platform":"github","username":"fixture","source":"owner provided"}]}]}

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-native "C:/private/ground_truth.json" "C:/private/ground_truth.sha256" "C:/private/expanded-input.json" "C:/private/supplemental-seeds.json"'

The original answer-key denominator stays fixed. Supplemental accounts themselves are treated as seed echoes and excluded from discovery counts. The manifest digest is recorded in the report, and dashboard comparisons group reports with the same supplemental input digest. Keep the manifest and reports local.

See the [capability roadmap](docs/ROADMAP.md) for planned discovery features.

## Business directory (experimental)

With Show expert pages ticked in Settings, open Business records and load a local JSON array of public business records.
Each record needs a name, city, region and HTTP(S) source URL. For example:

    [{"name":"Example Orchard","city":"Northfield","region":"VA","source":"https://example.invalid/orchard"}]

Enter all three fields and select Compare records. Matches normalize case and punctuation. Multiple matching records are shown as ambiguous. Source URLs are displayed for manual verification. Directory records are held in memory locally.

Run the separate offline synthetic fixture evaluation with an unused report path.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-directory-fixture "C:/private/directory-fixture.json"'

The directory fixture has its own denominator. The existing account benchmark retains its fixed denominator.

## Account evidence (experimental)

With Show expert pages ticked in Settings, open Account records to review local, dated observations of a supplied authorized account. Import a JSON array such as this synthetic example.

    [{"account_url":"https://example.invalid/account-a","observed_on":"2025-03-01","status":"present","source_url":"https://example.invalid/source-one"}]

Use valid dates in YYYY-MM-DD format and one of the statuses `present`, `unavailable` or `uncertain`. The timeline uses the supplied account URL, orders observations newest first, removes identical rows and flags dates with both present and unavailable observations. Verify the supplied source URLs independently. The directory and timeline files are local inputs.

Run the separate synthetic timeline regression with an unused report path.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-account-evidence-fixture "C:/private/account-evidence-fixture.json"'

The fixture measures retrieval of source observations for the requested account URL, including duplicate records, conflicting statuses and unrelated account URLs. Its denominator is independent of the private username benchmark.

## Supplied profile links and affiliation evidence

Open BeReal and Venmo links under More tools to validate the syntax of a supplied BeReal sharing link (`https://bere.al/fixture`) or a Venmo profile link (`https://venmo.com/u/fixture`). The app recognizes exact service hosts and direct identifier paths. Account existence and ownership require confirmation from the account holder. No network request or payment is made. BeReal describes its sharing workflow in the [Help Center](https://help.bereal.com/hc/en-us/articles/7350581733277-Username-Full-Name).

Open Schools and groups under More tools to record college/university or sorority information from voluntarily supplied evidence. Enter an organization, relationship, dated source reference and reviewer assessment. Records can be removed or explicitly saved as local JSON to a new path. Check a supplied affiliation claim compares the organization and role against the records and highlights conflicting reviewer assessments. Assessment is user-provided. The app does not query membership listings or identify an individual's affiliations.

## The search box

The box on the Search page takes anything: a username, profile link, real name, phone number, email, address, website, VIN or Bitcoin address. Under the box Vidocq says what it takes the text for. If that is wrong, choose the right kind from the list next to it, which is also the way to look up a license plate. A phone number, address and so on opens on its own page. When there are several things to look up, the Results page lists them with a line about each and **See everything**. An email is also searched as a username and as a website. Only for big mailbox companies such as Gmail the website is not looked up, because it says nothing about the person. Names like alex.me are looked up both as a website and as a username. Several usernames can be searched at once, but only one of each other kind.

## Phone numbers

Open Phone number and type a number the way it is usually written. Spaces, dashes, brackets, `00`, `011`, `tel:` links and extensions are accepted. Choose the country when the number has no country code.

Looking a number up sends it to [Wikidata](https://www.wikidata.org/) and [OpenStreetMap](https://wiki.openstreetmap.org/wiki/Overpass_API), which list numbers of organizations, businesses and some public figures. For North American numbers it is also sent to the [FCC list of unwanted calls](https://opendata.fcc.gov/d/vakf-fz8e). A source that gives no answer is listed under "Couldn't check". The page also shows accounts in saved searches that contain the number. "Search Google for it" opens the browser only when clicked.

The country, place, first phone company and kind of number come from data inside the app, see [crates/vidocq-app/data](crates/vidocq-app/data/README.md). They describe where the number started, not where its owner is now. No free public source names the owners of most private numbers, and Vidocq does not guess. When a source names somebody who may be a person, **Search this name** looks for them on the Real name page.

- **From your saved addresses** appears under a phone lookup when something saved with the number shows an address that you looked up before, or something saved with that address shows the number. The Address page has the same hint the other way round, **From your saved phone numbers**. Names, web page titles and previews, the phone number on the map and your own notes are compared. Pages that may be about something else come last and are marked. Street and house number are compared, and Vidocq says so when the town is not confirmed. It asks no website anything. These are leads, not proof.

Run the independent offline fixture with an unused report path.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-phone-fixture "C:/private/phone-fixture.json"'

The v3 fixture uses [NANPA](https://www.nanpa.com/numbering/555-line-numbers) and [Ofcom](https://www.ofcom.org.uk/phones-and-broadband/phone-numbers/numbers-for-drama) reserved fictional ranges and malformed input strings. Extensions and a missing bracket, which v2 rejected, are now read. Its scores use a separate denominator from the account discovery benchmark.

## Web search

Looking up a phone number or address also searches the web with [DuckDuckGo](https://duckduckgo.com/) and [Bing](https://www.bing.com/), and so does a username search (with fewer questions for each name when there are more than three). Each is asked in several spellings, such as "1428 S Main St" and "1428 South Main Street", and pages found twice are listed once. Pages that clearly show what you looked up come first, the rest are under "Other pages". Google and Brave turn automatic visitors away, so they are not asked. Vidocq opens a Microsoft Edge window, or Google Chrome when Edge is missing or doesn't start, reads the titles, previews and links of the results, and closes the window after up to about a minute. This needs no key. The window has an empty temporary profile, which is deleted afterwards. When the search page asks whether a person is there, answer it in the window: Vidocq never answers for you. An engine that asks this waits until the other one is done. "Skip the rest of the web search" closes the window and keeps what was found. If you close the window yourself, that search stops, and **Try again** opens a new one. A number or address you open from the list of earlier lookups shows the saved answer, including what couldn't be checked back then; nothing is asked until you press **Try again**.

Pages whose preview contains the number or address come first. The others are listed separately because they may be about something else. Pages of people finders are listed too, with a note that they are often out of date. Checking a person under People does not search the web.

## Sites that block the check

Some sites, such as VSCO, Instagram, Reddit and LinkedIn, only answer a real visitor. Under "Couldn't check", press **Check in a window**. The page opens in the same kind of temporary browser window that the web search uses. If the site asks whether you are a person, wait a few seconds: a second, normal window opens, because some sites never accept an answer in a window that a program controls. Answer there and close that window. Vidocq never answers for you. It then reads the public page and adds the account, with its name, bio and picture, to the results. The usual accuracy rules still apply, including the check with a made-up name.

LinkedIn often asks visitors to sign in, and Threads does so for names that don't exist. Vidocq then says that it couldn't check.

## Old pages

Paste a link to see copies that the [Wayback Machine](https://web.archive.org/) kept, at most one per month. **See old versions** on a match does the same for that profile. The link is sent to web.archive.org. For a known profile its other addresses are asked too, such as twitter.com for X. Most pages were never copied, so no copy doesn't mean that a page never existed.

## Real name

Type a first and last name, and a city, job or school if you know it. Vidocq asks DuckDuckGo and Bing two questions each in a browser window: one about the whole web, and one only on sites where people use their real name, such as LinkedIn and Facebook. Pages that also mention the city or job come first. A button searches for the username of a profile on other sites. Many people share a name, so these are possible matches and never proof. Nothing the search finds is left out. People-finder sites have a section of their own, because they are often out of date and mix up people. The list is not saved.

With a **School website** such as `uic.edu`, up to three more questions look for the person on the school's pages and on honor rolls.

**Handle ideas** on the same page lists usernames that the person may have, such as `sarahmiller`, `s.miller` and `miller_sarah`, as soon as a first and last name is typed. They are guesses from the name, and none of them is proof. Nothing is searched until you click one, which starts a normal username search for it. If another search is still running, the username is put into the search box instead. Only names in Latin letters give ideas; accents are left out. When the username of a profile in the list has a part of the name in it, Vidocq says which part.

With a school website, **Email guesses** also lists addresses the person may have there, such as `sarah.miller@uic.edu`. None of them is proof; click one to check it on the Email page.

**Venmo guesses** lists likely Venmo usernames such as `sarah-miller-1`, and **Family or related names** lists the names that people-finder sites show next to the person; click one to search for it. Both are leads, not proof.

- **Well-known people** on the same page lists some public figures with their main username, such as Kai Cenat with `kaicenat` on Twitch. Click a name to fill it in, or the username to start a normal username search for it. The list is inside the app and asks no website anything. These are leads, not proof: usernames change, and other sites can have somebody else under the same one.

## Email

Searches the web for pages that show the address, see Web search. Also tells whether it belongs to a website that gives out throwaway addresses, using a list inside the app, see [crates/vidocq-app/data](crates/vidocq-app/data/README.md). The web pages are not saved. An address that is not on the list can still be fake. A button searches for the part before the @ as a username.

## Website

Shows who registered a web address, since when, through which company, and who runs the server. Vidocq asks the official registries directly: the one for the ending (such as .com), the company that sold the name, and the one for the server's internet address. The website itself is not opened. Owners are often hidden.

## Photo

Shows the place, date, camera and other details stored in a photo file (JPG, PNG, WebP, HEIC, AVIF or TIFF). The file is read on the computer and not sent anywhere. Most social media sites remove these details, and anybody can change them. **Search with Google**, **TinEye** or **Yandex** copies the picture, without the hidden details, and opens the website. The photo is only sent when the user pastes it there with Ctrl+V.

## Car

Type a VIN to see the make, model, year, engine and factory, recalls for the model, and safety checks with the mileage in New York State. A VIN or a US license plate is also looked up in public records that name somebody: New York City taxis and hire cars (license holder), New York car sharing (the rental company) and roadside checks of trucks and buses across the US (the company running them). Registration records of private cars are closed by US law, so for most cars the owner is not public. Records come from NHTSA, the US Department of Transportation, New York City and New York State.

## Bitcoin

Type an address to see the balance, the totals, and every payment in and out with its date, the other addresses and the dollar value on that day. If the US Treasury's sanctions list names the owner of the address, or of an address it traded with, the name is shown. Other owners are not public. The address is sent to blockstream.info, or to mempool.space if that doesn't answer; prices come from mempool.space.

## VSCO

The **VSCO** page takes one username or profile link. **Look it up** opens the profile in a browser window, shows its name, text and picture, and saves the answer in History. **Save all photos** saves the public photos without looking it up first.

## Instagram and TikTok

Saves the posts of one profile: photos and videos, named by date, with a list of all files. Choose the site, type the username and pick a folder. A browser window opens, and the first time the user logs in there with their own account. Vidocq never reads the password. The window then scrolls through the profile, and Vidocq saves what the page loads for itself. Run it again later to get only the new posts.

The login stays in a browser folder of its own on this computer (`%LOCALAPPDATA%\Vidocq\logins`) until **Log out of both** deletes it. Both sites forbid automatic saving and can lock or ban the account that is used. Posts of private accounts are left out, even when the user may see them, and so are stories that are not in a highlight. The posts belong to the person who made them.

**Save highlights** saves the photos in the story highlights of an Instagram profile, which often stay when the posts are deleted. TikTok doesn't show highlights. It uses the same folder and login as saving posts. Each highlight gets a folder with its title, or `highlight-` and its number when the title has no letters or digits. When two highlights have the same title, both get their number too. The photos are numbered `01`, `02` and so on. Run it again later and only new photos are added, with the next free numbers; a photo with the same SHA-256 or look fingerprint as one in that folder is not saved twice. Videos are not saved, but links to their highlights are listed, and the number at the end of a link says which item it is. Vidocq opens at most 50 highlights in one run and names the ones it couldn't read. **Stop** keeps the photos that were already saved, and so does **That's enough, save these**, which also shows what was missed. When the profile is private, Vidocq tries anyway and saves what the site shows to the account you log in with; when it shows nothing, Vidocq says so. Instagram can show the owner that the account you use looked at a highlight.

- **Save tagged posts** saves the photos and videos that other people posted and tagged an Instagram profile in. They go to a folder of their own, such as `Instagram - username tagged`, and `posters` in its `manifest.json` says who made each post, by the code in the file name. Nothing is saved when the profile is private, and posts of private accounts are left out. TikTok has no tagged list.
- **Mentions** under More tools shows whom the saved posts of a profile tag or mention: tagged accounts and co-authors on Instagram, @names in captions on TikTok. Choose the folder with the posts and click a name to search for it. The names are leads, not proof. They are in `manifest.json` next to the posts; posts saved by an earlier version have none until you save that profile again. **Suggested for you** on the same page lists the accounts Instagram suggested on the profile while its posts were saved.

## Following and followers

**Following & followers** under More tools saves whom an Instagram or TikTok profile follows and who follows it. Choose the site, type the username and press **Get follows**. **Save follows** on a match in the results opens the page with the name filled in. It uses the same browser window and login as saving posts, so the same warning applies: both sites forbid automatic reading and can lock or ban the account that is used. Vidocq scrolls through both lists and saves the usernames and the time (UTC) to `%LOCALAPPDATA%\Vidocq\follows`, in a folder for each site. Run it again later to see who is new and who is gone; only the latest lists are kept. **Stop** keeps the names read so far and marks them as a partial result. Names from last time stay in such a list, nobody is called gone because of it, and names that no run had read before are not called new afterwards.

When the profile is private, Vidocq tries anyway and saves the lists only if the site shows them to the account you log in with. Vidocq reads at most 10,000 names of each list, and doesn't call anybody gone from a list that was cut off there. When the site shows far fewer names than it counts, Vidocq says so and keeps the names from last time. Following somebody does not prove that two people know each other.

## Friend edges

**Friend edges** under More tools shows the accounts that a profile follows and that follow it back. They are likely real-life friends, but this is not proof. It reads only the lists saved on the **Following & followers** page and asks no website anything. Choose one of the saved profiles; the newest is shown first. Click a name to start a normal username search for it. If another search is still running, the name is put into the search box instead. **One-way** lists the accounts that follow in only one direction. When a saved list is incomplete, Vidocq says so, because friends may be missing.

## Watch list

**Watch list** under More tools keeps the usernames that you want to look at again. Type one there, or press **Watch this search** in the results; pressing **Watched** takes it off again. **Check watched now** checks one after the other, like **Search again and compare**, and lists what changed since the last check, the newest check first. Nothing is checked by itself.

Checking sends the usernames to the same sites again and to no others. The web is not searched. A name that you typed on this page is searched for the first time at its first check, on the sites ticked on the Search page, so its changes show up from the second check. Every check is saved under History. When a check can't be done, the reason is next to the name, and Vidocq goes on with the next one. If the last check was deleted from History, the one after that starts over. When a site gives no answer in one check, the next one is compared with its latest real answer. **Stop** ends the whole round. The list and all changes ever found are in `%LOCALAPPDATA%\Vidocq\watch.json`. The page shows the newest 20 checks, and the rest under **Older checks**.

## Twitch clips

**Twitch clips** under More tools lists the public clips of a Twitch channel and saves their thumbnails. Type the channel name and press **Get clips**. **Save clips** on a Twitch match in the results opens the page with the name filled in. No login is needed; the name is sent to gql.twitch.tv, which Twitch's own website uses too, so this can stop working when Twitch changes it. Vidocq gets the 500 most watched clips at most, 100 at a time, and says so when there are more. Twitch often refuses everything after the first 100 to visitors without a login; Vidocq then keeps the ones it got. The videos themselves are not saved, but every clip in the list has a link.

The thumbnails go to `%LOCALAPPDATA%\Vidocq\pictures\twitch`, in the folder `clips` of the channel. `clips.json` there has the title, views, length, date and link of each clip and when Twitch last listed it (UTC). A clip that Twitch no longer lists stays in it. `manifest.json` says where each thumbnail came from, when it was saved and its SHA-256 fingerprint. Run it again later and only new thumbnails are loaded, while the details are brought up to date. **Stop** keeps the thumbnails that were already saved. Clips without a thumbnail, or whose thumbnail couldn't be saved, are listed with the reason. Other people can make clips of a channel, so a clip's title is often not the channel owner's.

## Frame from a video

**Frame from a video** under More tools saves the picture at one moment of a video. Paste the link to the video, type the time as `48:40`, `1:02:03` or `48:40.5`, and press **Save frame**. This needs two free programs that are not part of Vidocq: [yt-dlp](https://github.com/yt-dlp/yt-dlp) and [ffmpeg](https://ffmpeg.org/). Vidocq looks for them in the folders of PATH and a few usual places, and says which one is missing. The link goes to yt-dlp, which asks the website of the video without a login and without your own yt-dlp settings.

Only about four seconds around the moment are downloaded, up to 1080p. If the site can't send a part, Vidocq downloads the whole video when it is at most 60 minutes long, and otherwise says that it didn't work. A download that takes more than 10 minutes is given up. The picture goes to `%LOCALAPPDATA%\Vidocq\pictures\_video`, named after the title and the time, such as `Graduation-004840.jpg`. `manifest.json` there has the link, title, moment, when it was saved (UTC) and the SHA-256 fingerprint of each picture. The downloaded video is deleted afterwards, also after **Stop**. When a link leads to a list of videos, the first one is used. Streams that are still live don't work.

- **Transcript search** under More tools finds the moments in a video where a name or other words are said. Paste the link, type the words and press **Find in transcript**; click a line to open the video there (links that are not from YouTube open at the start). It needs yt-dlp too, but not ffmpeg, and downloads only the subtitles. A video without subtitles can't be searched, and automatic subtitles often spell names wrong.

## Reverse image search

**Reverse image search** under More tools asks [Yandex Images](https://yandex.com/images/) which web pages show a picture. Paste the address of the picture, which starts with `https://` or `http://`, and press **Search**, press **Choose file…** to pick a JPEG, PNG, GIF or WebP picture of up to 8 MB, or press **Search** next to a picture that Vidocq saved: profile pictures, old pictures and Twitch clip thumbnails. Frames from videos are not listed, because they have no address on the web. No key or login is needed. Yandex is a Russian search engine. For an address, it opens the picture itself. A file you choose is uploaded to it whole, including details stored in it such as where it was taken. The answer is not saved.

For a chosen file, Vidocq also looks for a face. If there is one, the largest face is cut out, with a little space around it, and searched for on its own; the results are under **Face**, next to **Full picture**. This needs the face models that **Face match** downloads. **Look for this face** then visits up to 20 of the pages found, compares the pictures on them with the face, and lists the likely and possible matches. Those pictures are saved in the `_found` folder with the other saved pictures.

The list has the title and website of every page that Yandex names in its first answer, each once. Yandex also names pages with pictures that only look alike, so open a page before relying on it. When Yandex can't open the picture, Vidocq says so instead of saying that there are no pages. That happens when the picture is gone or its site keeps Yandex out, and some sites, such as Instagram, use addresses that stop working after a while. The address of an old picture can lead to a newer one by now. When Yandex asks whether you are a person, Vidocq says so and stops; try again in a few minutes. This reads Yandex's normal web page, so it can stop working when Yandex changes it.

- **Picture matches** under More tools lists accounts that have the same saved profile picture, also on different sites or under different usernames. Press **Scan saved pictures**, then click an account to search for its username. It reads only what **Save pictures** saved and asks no website anything. People reuse pictures, so a match is a lead, not proof. Copies that a site resized or compressed match too, but a cropped one can be missed.

## Saving photos

The VSCO page has a **Save all photos** button, and a VSCO match in the results has a **Save photos** button. Choose a folder and Vidocq opens the profile in a window, scrolls to the end and saves the photos that everyone can see, in the largest size the site hands out. Run it again later and only new photos are added. Photos that could not be saved are listed with the reason and a link to look at them, and **Try the missing ones again** gets only those. Vidocq also says so when VSCO stops giving its list before the end. "All photos.html" in the same folder shows them all, with where they came from, a SHA-256 fingerprint of each file and what the last run missed. Dates in file names are worked out from the site's photo numbers and can be wrong. Videos and journals are not saved, but links to the videos are listed. Vidocq does not sign in, use a key or get past private pages. The photos belong to the person who made them.

## CleanSweep

**CleanSweep** finds photos and videos that are in your folders more than once. It is a tool of its own: it has nothing to do with searches, History or cases, and everything happens on your computer.

Choose the folder that holds your subfolders and press **Scan**. It finds identical files and, with **Look-alikes too**, also crops, smaller copies, rotated photos, watermarks and shortened videos. What it finds is sorted into piles: big identical files (100 MB or more), identical photos, identical videos, photos in another size or quality, turned ones, cropped ones, edited ones and look-alike videos. **Go through them** shows a pile set by set, and you choose which copy stays. Piles of identical files also have a button that removes all extra copies at once and keeps the one in the oldest subfolder. Look-alikes are never removed without a look. The copy that stays gets the earliest date of all its copies.

The identical piles appear as soon as they are known. You can work through them while Vidocq still looks for look-alikes; those piles are added when they are found. **Stop** ends the search and keeps the piles that are there.

**Delete all…** in a set removes every file of it, the original too, after asking. For look-alikes that includes identical copies of each one.

**Dry run** is on when Vidocq starts, so nothing is removed until you switch it off. Removed files go to the Recycle Bin. On a drive without one, or when a file is too big for it, they go to a `_duplicates` folder instead. A video that takes more than 2 minutes to read is only checked for identical copies, and CleanSweep says so. A file that changed after the scan is never removed.

**Leave subfolders alone…** lists the subfolders. Ticked ones, with everything inside them, are not opened, compared or changed. The choice is remembered.

Click a preview to look at it over the whole window, to zoom, and to compare two copies side by side. Videos play there with sound; side by side, you choose which of the two you hear. Keys in the review: 1-9 choose, Enter merge, S skip, B back, V view.

CleanSweep keeps its choices and what it knows about files in `%LOCALAPPDATA%\CleanSweep`, together with the separate CleanSweep app, so a second scan is faster. The matching is in `crates/cleansweep-engine`. The decoders for HEIC photos and videos come from the packages in `workers/decoders/requirements.txt`; their licenses are in `LICENSES.txt` next to the unpacked decoders in `%LOCALAPPDATA%\Vidocq\decoders`.

## People

A person holds the usernames, single accounts and phone numbers that you say belong together. "Check everything now" looks for each username on all selected sites, looks at each saved account again and looks up each phone number, then shows what changed. An account is compared with its latest real answer, so one failed check does not hide a later change. Vidocq never adds an account to a person by itself.

- **Find alt accounts** on the page of a person lists accounts that may also be theirs, the most likely first. It compares only what is already saved: the last check of the person, follow lists, profile pictures and, with **Use saved posts…**, the posts of one account. It asks no website anything and never adds an account by itself. Each one has a score of up to 100 with its parts and reasons: links and bio 30, picture 25, username 20, follows 10, tags and mentions 10, and 5 for a private account with at most 150 followers. Only TikTok says whether an account is private when it is checked. Follows, tags or being private never list an account on their own, because friends do that too. "Confirmed" means that a saved account links to it or names it, which can still be a friend. **Add as lead** puts it on the person's list, marked as a lead; it says nothing about other accounts until you press **Belongs to this person**.
- **Person graph** under More tools draws the accounts from the latest check of a person, with a line and its reason where two of them are linked. Click an account for all its links and a button to search its username. It asks no website anything, and the lines are leads, not proof.
- **Import a report** under More tools reads a report from a people-search site and lists its names, phones, emails, addresses and relatives as leads, each with the place in the report it came from. Paste the report as JSON or plain text, or give the link of a Google Doc that everyone with the link can open. Click a lead to look it up, or add a phone number or address to a person. The report is read on your computer and not saved. Until you click a lead, only a Google Doc link is sent, to Google.

## Addresses

Open Address and type an address the way it is written on a letter. When it fits several places, choose the right one from the list. Units such as "Apt 4" are left out of the lookup, because maps only know buildings.

Looking an address up sends it to the [OpenStreetMap search](https://operations.osmfoundation.org/policies/nominatim/). The building is then looked up in [Wikidata](https://www.wikidata.org/), for its owner, operator and tenants, and in the [GLEIF register](https://www.gleif.org/) of companies. A source that gives no answer is listed under "Couldn't check". The page also shows accounts in saved searches that contain the street and house number. "See it on Google Maps" and "Search Google for it" open the browser only when clicked.

Vidocq names the businesses, organizations and people that its map and company sources connect to the address, one-person businesses too. Those sources don't list who lives at a private address, but pages from the web search may. A company can be registered at an address without working there. Map data is © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright).

"Are two addresses the same?" compares two addresses on the computer only, without checking that they exist. It ignores differences in spacing and capitals, and says so when a missing unit, region or postal code leaves the answer open.

Run the independent synthetic address fixture with an unused report path.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-address-fixture "C:/private/address-fixture.json"'

The fixture evaluates equivalent fields, distinct addresses, omitted units and incomplete records using invented addresses. It has its own scoring denominator.

## Association review and evidence integrity (experimental)

With Show expert pages ticked in Settings, open Compare two accounts and import a local JSON array of supplied evidence for authorized accounts. Each record contains the two account URLs, an observation date, a reviewer assessment (`supports`, `contradicts` or `uncertain`), a source URL and, optionally, a recorded `artifact_sha256`. Example:

    [{"first_account_url":"https://example.invalid/a","second_account_url":"https://example.invalid/b","observed_on":"2025-01-01","assessment":"supports","source_url":"https://example.invalid/source"}]

Enter both account URLs to review their direct evidence. Reversed pairs and duplicate records are handled consistently. Conflicting assessments remain visible. Reviewers can check the original source independently. The integrity tool compares a local artifact with a recorded SHA-256 value to detect changed bytes. An intact artifact still requires source and claim review.

Run the independent offline fixture with an unused report path.

    Start-Process ./dist/Vidocq.exe -Wait -PassThru -ArgumentList 'benchmark-association-fixture "C:/private/association-fixture.json"'

The synthetic fixture checks direct pairs, unrelated pairs, contradictory and uncertain records, duplicate evidence, and modified artifact detection. Its denominator is independent of the username benchmark.
