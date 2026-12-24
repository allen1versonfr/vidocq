# Sherlock's sites, tested

On 2026-12-24 every one of the 481 sites in Sherlock 0.16.2 was asked about the account that Sherlock itself names as an example, and about two made-up names. Sherlock's own rules decided the answers. The test ran once, from a data centre, which many sites refuse, so "blocked" says nothing about how a site behaves on a home connection.

155 of these sites were removed afterwards, see [REMOVED_SITES.md](REMOVED_SITES.md).

Added to the Rust engine in v0.37.0: Kick, Substack, Archive.org, Telegram, Pinterest, Linktree, Venmo, Reddit, Snapchat, Letterboxd, LinkedIn, Medium and Threads.

## Worth moving to the Rust engine

**First: structured answers.** A real account was found and a made-up one was not. Most fit `sites.json` without new code.

Docker Hub, Freelancer, Substack, Speedrun.com, Archive.org, Nightbot, Pronouns.page, TETR.IO, pixelfed.social, mastodon.xyz, WordPress, Kick, Roblox

Kick, Archive.org, Substack, Speedrun.com, WordPress and Roblox were tested at a different address than the one Sherlock uses. Roblox answers with a search list, so the exact name has to be picked from it.

**Second: public profile pages.** The page of a real account names it, and a made-up name gives a different answer.

Telegram, Pinterest, SoundCloud, tumblr, Linktree, About.me, Flickr, Disqus, Venmo, DeviantArt, Flipboard, HackerOne, Pastebin, Dribbble, osu!, Medium, Bandcamp

**Third: well known, but blocked or unclear here.** Try these with "Check in a window" on a normal PC first.

Reddit, Snapchat, Patreon, Letterboxd, Behance, BuyMeACoffee, LinkedIn, threads

## Junk

**Says yes to made-up names (29).** The site answers normally and Sherlock calls it a match. Some of these sites are fine and only Sherlock's rule is broken.

Apple Developer, Apple Discussions, Archive.org, authorSTREAM, Championat, Codolio, F3.cool, GeeksforGeeks, Hashnode, Houzz, Hubski, igromania, Instapaper, Kongregate, Memrise, mercadolivre, Odysee, opennet, OurDJTalk, PCGamer, Rarible, Reddit, Scribd, Shelf, SlideShare, social.tchncs.de, Spotify, Trakt, Velomania

**Says yes when refused or not found (20).** Sherlock takes a block page, an error page or a "not found" page for a match.

7Cups, Airliners, AniWorld, Chatujme.cz, dailykos, Discord.bio, fixya, GaiaOnline, hunting, interpals, NitroType, ObservableHQ, phpRU, ReverbNation, RocketTube, TryHackMe, Vero, Wikipedia, Wowhead, YandexMusic

**Misses its own example (61).** The account or site is gone, the address changed, or the rule is out of date.

2Dimensions, All Things Worn, Anilist, Archive of Our Own, Ask Fedora, BabyRu, Bazar.cz, BitBucket, Bitwarden Forum, Career.habr, Chollometro, Coinvote, Cracked, Cracked Forum, DeviantArt, Duolingo, eGPU, Fanpop, freecodecamp, GetMyUni, GNOME VCS, Gravatar, HackerSploit, HotUKdeals, ImgUp.cz, Instructables, Intigriti, irecommend, Kaggle, Kick, Kik, LinkedIn, moikrug, Monkeytype, mstdn.io, Ninja Kiwi, NotABug.org, Opensource, Periscope, PlayStore, Polygon, Polymart, Pychess, PyPi, RedTube, Roblox, RoyalCams, satsisRU, Sbazar.cz, Slant, Splice, Splits.io, SportsRU, svidbook, Topcoder, toster, Tuna, uid, WICG Forum, Xbox Gamertag, YouPic

**No answer (14).** Could not be reached at all.

Aparat, BreachSta.rs Forum, Chaos, datingRU, forum_guns, HubPages, Motherless, Needrom, Newgrounds, PocketStars, PromoDJ, RuneScape, Trovo, Twitter

**Not a profile check.** HudsonRock reports stolen login data, not an account. Discord, Minds, Holopin and omg.lol only say that a name is taken, without a profile to look at.

## Could not be judged here

**Blocked (109).** 1337x, 9GAG, Academia.edu, ArtStation, Autofrage, Avizo, babyblogRU, Behance, BiggerPockets, BongaCams, Bookcrossing, BOOTH, BuyMeACoffee, CGTrader, Chess, Clapper, CloudflareCommunity, Code Snippet Wiki, Codeberg, Codepen, CodeSandbox, ColourLovers, CSSBattle, Cults3D, CurseForge, DigitalSpy, Discogs, Diskusjon.no, DMOJ, drive2, eintracht, Eintracht Frankfurt Forum, Envato Forum, Erome, exophase, Exposure, EyeEm, Fandom, Finanzfrage, FortniteTracker, Freesound, GameFAQs, Gamespot, Genius (Artists), Genius (Users), Gesundheitsfrage, Giant Bomb, GitHub, Gutefrage, Harvard Scholar, Hive Blog, Instagram, IRC-Galleria, Itch.io, Jellyfin Weblate, jeuxvideo, Jimdo, kaskus, Kvinneguiden, LeetCode, LemmyWorld, Letterboxd, LibraryThing, Lichess, MMORPG Forum, Motorradfrage, MuseScore, nairaland.com, namuwiki, Nextcloud Forum, npm, Open Collective, Patched, Patreon, PepperealsUS, Pinkbike, Polarsteps, ProductHunt, prog.hu, programming.dev, PSNProfiles.com, Rajce.net, Rate Your Music, Realmeye, Redbubble, Reisefrage, ResearchGate, Rumble, Slack, Slashdot, Smule, Snapchat, SourceForge, Speedrun.com, Sporcle, Sportlerfrage, Steam Community (User), SWAPD, Tellonym.me, Topmate, Tweakers, Unsplash, Untappd, Velog, Vjudge, VSCO, Weblate, Weebly, Windy

**Unclear (3).** chaos.social, Empretienda AR, SmugMug

## Works in Sherlock

These 245 gave the right answer. Many are small forums, so they are low priority unless listed above.

About.me, addons.wago.io, AdmireMe.Vip, Airbit, akniga, AllMyLinks, APClips, Arduino Forum, Asciinema, Atcoder, Audiojungle, AWS Skills Profile, Bandcamp, Bezuzyteczna, BioHacking, Blipfoto, Blitz Tactics, Blogger, Bluesky, BoardGameGeek, BraveCommunity, BugCrowd, BuzzFeed, Caddy Community, Car Talk Community, Carbonmade, Carrd, CashApp, Cfx.re Forum, ChaturBate, Choice Community, Clozemaster, Clubhouse, CNET, Codecademy, Codechef, Codeforces, Coders Rank, Coderwall, Codewars, Contently, Coroflot, couchsurfing, Cplusplus, Credly, Crevado, Crowdin, CryptoHack, Cryptomator Forum, CTAN, CyberDefenders, d3RU, DailyMotion, dcinside, Dealabs, DEV Community, devRant, Discord, Discuss.Elastic.co, Disqus, Docker Hub, Dribbble, Fameswap, fl, Flickr, Flightradar24, Flipboard, Football, Forum Ophilia, Fosstodon, Framapiaf, Freelancer, furaffinity, geocaching, Giphy, GitBook, Gitea, Gitee, GitLab, GoodReads, Google Play, Gradle, Grailed, Gumroad, habr, Hackaday, HackenProof (Hackers), HackerEarth, HackerNews, HackerOne, HackerRank, HackMD, hackster, HackTheBox, Heavy-R, Holopin, HudsonRock, Hugging Face, Icons8 Community, IFTTT, Ifunny, Image Fap, Imgur, imood, Ionic Forum, Issuu, Itemfix, jbzd.com.pl, Joplin Forum, Jupyter Community Forum, Keybase, kofi, kwork, Laracast, last.fm, Launchpad, leasehackr, LessWrong, Linktree, LinuxFR.org, Listed, LiveJournal, livelib, Lobsters, LOR, LottieFiles, LushStories, Mamot, mastodon.cloud, mastodon.social, mastodon.xyz, Medium, minds, Minecraft, MixCloud, mstdn.social, MyAnimeList, Mydealz, Mydramalist, MyMiniFactory, Myspace, n8n Community, NationStates Nation, NationStates Region, Naver, NICommunityForum, Nightbot, NintendoLife, nnRU, note, Nothing Community, Nyaa.si, omg.lol, OpenGameArt, OpenStreetMap, osu!, Outgress, Packagist, Pastebin, PentesterLab, Pepperdeals, PepperNL, PepperPL, pikabu, Pinterest, pixelfed.social, Platzi, Playstrategy, Plurk, Pokemon Showdown, Pornhub, pr0gramm, Preisjaeger, Promodescuentos, Pronouns.page, Python.org Discussions, Rclone Forum, Replit.com, Ruby Forums, RubyGems, Scratch, SEOForum, sessionize, ShitpostBot5000, Signal, Sketchfab, Slides, SOOP, SoundCloud, SoylentNews, SpaceHey, SpeakerDeck, Spells8, spletnik, Star Citizen, Status Cafe, Steam Community (Group), Strava, SublimeForum, Substack, Telegram, Tenor, Terraria Forums, TETR.IO, ThemeForest, TheMovieDB, threads, Tiendanube, TikTok, tistory, TnAFlix, TradingView, TRAKTRAIN, TrashboxRU, Trawelling, Trello, tumblr, Twitch, Typeracer, Ultimate-Guitar, Valorant Forums, Venmo, Vimeo, VirusTotal, VK, VLR, Wakatime, Warframe Market, Warrior Forum, Wattpad, WebNode, Wikidot, Wix, WolframalphaForum, Wordnik, WordPress, WordPressOrg, write.as, Wykop, xHamster, Xvideos, YouNow, YouPorn, YouTube, znanylekarz.pl
