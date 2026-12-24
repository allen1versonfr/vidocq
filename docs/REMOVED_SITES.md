# Sherlock sites that were removed

Since v0.37.0 Vidocq no longer asks Sherlock about 155 sites, by the owner's decision. Sherlock 0.16.2 lists 481. That left 307, plus 19 marked as adult that were always left out before v0.44.0 and are asked now, so 326 in all.

The list is in [workers/sherlock/removed.json](../workers/sherlock/removed.json). To bring a site back, take its name out of that file and build again. Vidocq's own Rust engine is not affected: it still checks Archive.org, Reddit and Spotify. Older saved searches keep their results from removed sites.

Every site was tested on 2026-12-24 from a data centre with its example account and made-up names. Sites that failed were tested again with two more made-up names and the names alex and john.

## Removed (155)

### Broken: said yes to made-up names (28)

Sherlock reported an account for names that nobody has. The sites are mostly fine; Sherlock's check is not.

Apple Developer, Apple Discussions, Archive.org, authorSTREAM, Championat, Codolio, F3.cool, GeeksforGeeks, Hashnode, Houzz, Hubski, igromania, Instapaper, Kongregate, Memrise, mercadolivre, Odysee, opennet, PCGamer, Rarible, Reddit, Scribd, Shelf, SlideShare, social.tchncs.de, Spotify, Trakt, Velomania

### Broken: never found anybody (32)

Said "not found" for the example account and for two common names, alex and john.

2Dimensions, BabyRu, Career.habr, Coinvote, dailykos, eGPU, freecodecamp, GetMyUni, Intigriti, Kaggle, Kik, moikrug, mstdn.io, NotABug.org, Opensource, Periscope, PlayStore, Polygon, PyPi, Roblox, RoyalCams, satsisRU, Sbazar.cz, Splice, Splits.io, SportsRU, svidbook, Topcoder, toster, WICG Forum, YandexMusic, YouPic

### Clutter: help forums and small forums (48)

Few people have an account there. Picked by hand.

Arduino Forum, Autofrage, babyblogRU, BioHacking, BraveCommunity, Caddy Community, Car Talk Community, Cfx.re Forum, Choice Community, CloudflareCommunity, Cryptomator Forum, DigitalSpy, Discuss.Elastic.co, Diskusjon.no, eintracht, Eintracht Frankfurt Forum, Envato Forum, Finanzfrage, Gesundheitsfrage, Gradle, Icons8 Community, Ionic Forum, Jellyfin Weblate, Joplin Forum, Jupyter Community Forum, Kvinneguiden, leasehackr, MMORPG Forum, Motorradfrage, n8n Community, Nextcloud Forum, NICommunityForum, Nothing Community, Patched, prog.hu, Python.org Discussions, Rclone Forum, Reisefrage, Ruby Forums, SEOForum, Spells8, Sportlerfrage, SublimeForum, SWAPD, Terraria Forums, Valorant Forums, Warrior Forum, WolframalphaForum

### Clutter: tiny, narrow or local sites (41)

Picked by hand.

akniga, Bezuzyteczna, Blitz Tactics, Clozemaster, Code Snippet Wiki, Coders Rank, Crevado, CryptoHack, CyberDefenders, d3RU, Dealabs, Fameswap, Football, Framapiaf, Harvard Scholar, Holopin, Itemfix, jbzd.com.pl, kwork, Listed, LOR, Mamot, Mydealz, nnRU, Nyaa.si, Outgress, PentesterLab, Pepperdeals, PepperealsUS, PepperNL, PepperPL, Playstrategy, Preisjaeger, Promodescuentos, ShitpostBot5000, SoylentNews, spletnik, Status Cafe, TRAKTRAIN, TrashboxRU, Trawelling

### Not profiles of people (6)

Groups, app developers, software packages, or a list of hacked computers (HudsonRock).

addons.wago.io, CTAN, Google Play, HudsonRock, NationStates Region, Steam Community (Group)

## Kept (307)

### Not decided: refused or did not answer the test computer (37)

Test on a normal PC before removing any.

7Cups, Airliners, Aparat, Bazar.cz, BitBucket, BreachSta.rs Forum, Chaos, chaos.social, Cracked, Cracked Forum, datingRU, DeviantArt, Fanpop, fixya, forum_guns, GaiaOnline, GNOME VCS, HubPages, hunting, ImgUp.cz, Instructables, irecommend, Needrom, Newgrounds, Ninja Kiwi, NitroType, ObservableHQ, Polymart, Pychess, RuneScape, Slant, Trovo, TryHackMe, Twitter, uid, Wikipedia, Wowhead

### Not decided: the second test did not finish (1)

phpRU

### Blocks the test computer (84)

Mostly well known sites that may work on a normal PC.

1337x, 9GAG, Academia.edu, ArtStation, Avizo, Behance, BiggerPockets, Bookcrossing, BOOTH, BuyMeACoffee, CGTrader, Chess, Clapper, Codeberg, Codepen, CodeSandbox, ColourLovers, CSSBattle, Cults3D, CurseForge, Discogs, DMOJ, drive2, exophase, Exposure, EyeEm, Fandom, FortniteTracker, Freesound, GameFAQs, Gamespot, Genius (Artists), Genius (Users), Giant Bomb, GitHub, Gutefrage, Hive Blog, Instagram, IRC-Galleria, Itch.io, jeuxvideo, Jimdo, kaskus, LeetCode, LemmyWorld, Letterboxd, LibraryThing, Lichess, MuseScore, nairaland.com, namuwiki, npm, Open Collective, Patreon, Pinkbike, Polarsteps, ProductHunt, programming.dev, PSNProfiles.com, Rajce.net, Rate Your Music, Realmeye, Redbubble, ResearchGate, Rumble, Slack, Slashdot, Smule, Snapchat, SourceForge, Speedrun.com, Sporcle, Steam Community (User), Tellonym.me, Topmate, Tweakers, Unsplash, Untappd, Velog, Vjudge, VSCO, Weblate, Weebly, Windy

### Works (185)

Found a real account and not the made-up names.

About.me, Airbit, AllMyLinks, Anilist, AniWorld, Archive of Our Own, Asciinema, Ask Fedora, Atcoder, Audiojungle, AWS Skills Profile, Bandcamp, Bitwarden Forum, Blipfoto, Blogger, Bluesky, BoardGameGeek, BugCrowd, BuzzFeed, Carbonmade, Carrd, CashApp, Chatujme.cz, Chollometro, Clubhouse, CNET, Codecademy, Codechef, Codeforces, Coderwall, Codewars, Contently, Coroflot, couchsurfing, Cplusplus, Credly, Crowdin, DailyMotion, dcinside, DEV Community, devRant, Discord, Discord.bio, Disqus, Docker Hub, Dribbble, Duolingo, Empretienda AR, fl, Flickr, Flightradar24, Flipboard, Fosstodon, Freelancer, furaffinity, geocaching, Giphy, GitBook, Gitea, Gitee, GitLab, GoodReads, Grailed, Gravatar, Gumroad, habr, Hackaday, HackenProof (Hackers), HackerEarth, HackerNews, HackerOne, HackerRank, HackerSploit, HackMD, hackster, HackTheBox, HotUKdeals, Hugging Face, IFTTT, Ifunny, Imgur, imood, interpals, Issuu, Keybase, Kick, kofi, Laracast, last.fm, Launchpad, LessWrong, LinkedIn, Linktree, LinuxFR.org, LiveJournal, livelib, Lobsters, LottieFiles, mastodon.cloud, mastodon.social, mastodon.xyz, Medium, minds, Minecraft, MixCloud, Monkeytype, mstdn.social, MyAnimeList, Mydramalist, MyMiniFactory, Myspace, NationStates Nation, Naver, Nightbot, NintendoLife, note, omg.lol, OpenGameArt, OpenStreetMap, osu!, OurDJTalk, Packagist, Pastebin, pikabu, Pinterest, pixelfed.social, Platzi, Plurk, Pokemon Showdown, pr0gramm, PromoDJ, Pronouns.page, Replit.com, ReverbNation, RubyGems, Scratch, sessionize, Signal, Sketchfab, Slides, SmugMug, SOOP, SoundCloud, SpaceHey, SpeakerDeck, Star Citizen, Strava, Substack, Telegram, Tenor, TETR.IO, ThemeForest, TheMovieDB, threads, Tiendanube, TikTok, tistory, TradingView, Trello, tumblr, Tuna, Twitch, Typeracer, Ultimate-Guitar, Venmo, Vero, Vimeo, VirusTotal, VK, VLR, Wakatime, Warframe Market, Wattpad, WebNode, Wikidot, Wix, Wordnik, WordPress, WordPressOrg, write.as, Wykop, Xbox Gamertag, YouNow, YouTube, znanylekarz.pl
