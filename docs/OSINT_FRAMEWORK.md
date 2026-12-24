# OSINT Framework, reviewed for Vidocq

[OSINT Framework](https://osintframework.com/) is a directory: 1,171 links in 33 categories, each to somebody else's tool or website. It has no engine or data of its own. This review went through all categories, using the framework's own data (price, sign-up, API, status) from 2026-12-24. The services marked "tried" answered a test request without a key on that day; the other links were not opened one by one.

## Worth building, best first

| # | Feature | What the user gets | Source | State |
|---|---|---|---|---|
| 1 | Website lookup | Who registered a site and when, where it runs, its older copies | RDAP (tried), DNS over HTTPS (tried), urlscan.io (tried) | Free, no key. Owners are often hidden. crt.sh gave an error when tried. |
| 2 | Photo check | Hidden data in a photo: place, date, camera. Plus buttons for reverse image searches. | Read on the computer itself | No service needed. Most social sites remove this data. |
| 3 | Email, continued | Whether the domain takes mail, and a public Gravatar profile | DNS over HTTPS (tried), Gravatar (tried) | Free, no key. Sends the domain or a fingerprint of the address. |
| 4 | Company and name check | Sanctions lists, offshore leaks, links between powerful people and companies | US Treasury list (tried), ICIJ Offshore Leaks (tried), LittleSis (tried) | Free, no key. Same names are common, so results are leads only. |
| 5 | Car lookup (VIN) | Make, model, year and factory of a vehicle. The owner only for New York taxis and hire cars, and the company for inspected trucks and buses. | NHTSA (tried) | Free, no key |
| 6 | Crypto address | Balance and number of payments of a Bitcoin address | Blockstream (tried) | Free, no key |
| 7 | Court records | US court cases that name a person or company | CourtListener | Needs a free account and key |

Built in v0.37.0: 1, 2, 5 and 6. The sanctions list of 4 is used for Bitcoin addresses.

## All 33 categories

| Category | Links | For Vidocq |
|---|---|---|
| Username | 19 | In the app. WhatsMyName is the best source of further sites, see below. |
| Email Address | 30 | Throwaway check added. More under 3. Leave out leaked passwords and tools that try sign-up or password-reset pages. |
| Domain Name | 146 | Under 1. Leave out attack and scanning tools. |
| Cloud Infrastructure | 23 | No. For testing company networks. |
| IP & MAC Address | 56 | Partly, as part of 1. An IP address does not lead to a person. |
| Images / Videos / Docs | 94 | Under 2 |
| Social Networks | 71 | Covered by the site list. Many of the listed tools need a login. |
| Instant Messaging | 21 | Telegram added. The rest needs accounts or the person's own files. |
| People Search Engines | 21 | Not asked directly. Since v0.41.0 their pages are shown when the web search finds them. |
| Dating | 13 | No. Sensitive, and mostly behind a login. |
| Telephone Numbers | 21 | In the app |
| Public Records | 49 | Court records under 7. Property and voter records lead to private homes. |
| Compliance & Risk Intelligence | 19 | Under 4. OpenSanctions needs a key. |
| Business Records | 32 | Partly in the app through GLEIF. More under 4. |
| Transportation | 26 | Cars under 5. Flights and ships only as links. |
| Geolocation Tools / Maps | 48 | In the app through OpenStreetMap |
| Search Engines | 77 | DuckDuckGo is in the app |
| Online Communities | 17 | Covered by the site list |
| Archives | 23 | Wayback Machine added as Old pages |
| Language Translation | 16 | No. The browser does this. |
| Mobile OSINT | 31 | No. For taking phone apps apart. |
| Dark Web | 18 | No. Risky for users and of little use here. |
| Disinformation & Media Verification | 19 | Reverse image search under 2 |
| Blockchain & Cryptocurrency | 34 | Under 6 |
| Classifieds | 11 | Only as links |
| Encoding / Decoding | 18 | No |
| Tools | 35 | No. Other programs like Vidocq. |
| AI Tools | 19 | No. Detectors of AI pictures are often wrong. |
| Malicious File Analysis | 33 | No. For virus research. |
| Cyber Threat Intelligence | 62 | No. For security teams. |
| OpSec | 47 | No |
| Documentation / Evidence Capture | 15 | In the app as Save proof and reports |
| Training | 7 | No |

## WhatsMyName

[WhatsMyName](https://github.com/WebBreacher/WhatsMyName) is a list of 691 site rules (CC BY-SA 4.0), not a program. Each rule has a sign for "exists" and one for "does not exist", which is stricter than Sherlock's rules.

Every site was asked once about its example account and a made-up name, with a short time limit and from a data centre:

- 281 gave the right answer both times, 159 blocked the test, 145 did not find the example, 86 were unclear, 20 did not answer.
- None said yes to the made-up name. Sherlock's list had 49 of those.
- 439 of the 691 are neither in Sherlock nor in Vidocq. Of these, 172 gave the right answer.

Added to the Rust engine in v0.38.0, with own rules: PayPal.Me, Revolut, eToro, StreamElements, Streamlabs, DonationAlerts, Tinder, LINE, OK.ru, Zhihu, GETTR, Boosty, TwitCasting, BitChute, Steemit, Neocities, Bio Site, Bio Link, mssg.me, FACEIT, Game Jolt, Habbo.es, BandLab, stats.fm, Peerlist, Codementor, iNaturalist, Vivino and Zomato.

Left out: Stack Overflow, because many accounts can share one name there, so a match would not point to one account. Picsart, because it failed a second test.

Blocked here but worth trying on a normal PC: Etsy, eBay, Quora, Fiverr, Kickstarter, Truth Social, Gab, Beacons, Quizlet and Depop.

Copying the list into Vidocq would bring its share-alike license along. The plan is to write own rules for chosen sites and use WhatsMyName only to learn which sites exist.
