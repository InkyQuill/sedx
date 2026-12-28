# Changelog

All notable changes to SedX are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.3.0](https://github.com/InkyQuill/sedx/compare/v1.2.0...v1.3.0) (2026-12-28)


### Features

* prepare independent files with --jobs ([d6438b7](https://github.com/InkyQuill/sedx/commit/d6438b7c517ee547e3970dbed15855f650f1594a))
* store independent zstd backups and schedule retention ([0542b46](https://github.com/InkyQuill/sedx/commit/0542b4604bf75dcafb6638475daa5cc81b98cef5))
* support GNU sed escaped line display ([82f8837](https://github.com/InkyQuill/sedx/commit/82f88371e3ee9e90d73f69ee8da65aba8ce51fcf))
* support sed character transliteration ([e7b26c9](https://github.com/InkyQuill/sedx/commit/e7b26c9d7e65358c039c3239c06da248cab1b923))
* support writing successful substitutions ([53a7fe9](https://github.com/InkyQuill/sedx/commit/53a7fe9916a28c81c119683473188e0983b9d2fe))


### Bug Fixes

* accept comments after closing groups ([695906a](https://github.com/InkyQuill/sedx/commit/695906aeb23ae45719e68709c1fbf3b5b9fcf99f))
* accept GNU append and insert text syntax ([6534ed5](https://github.com/InkyQuill/sedx/commit/6534ed576251dccba6c593f0777bc0988fe6b56d))
* accept inline change text in all script sources ([0786c34](https://github.com/InkyQuill/sedx/commit/0786c34a158c7608e11e216e1ee959a8c2d2a390))
* accept inline comments at GNU sed command boundaries ([fa1f18d](https://github.com/InkyQuill/sedx/commit/fa1f18d5c786220b09161117c4d3ec215e627cc2))
* align cycle exit reports across file processors ([b84622d](https://github.com/InkyQuill/sedx/commit/b84622d4f63f0415c26a20de9a67415f7fe52b09))
* align hold space reads with sed ([fa74776](https://github.com/InkyQuill/sedx/commit/fa74776cbc784847f920c580958d7c9b549c1c40))
* align streaming append output and multiline substitution reports ([b025bd6](https://github.com/InkyQuill/sedx/commit/b025bd6b2e038a1b262715836e2e9034f6bc3aed))
* align substitution print previews across processors ([7f6cc08](https://github.com/InkyQuill/sedx/commit/7f6cc082f1b991407c0b9a021dbb309358878023))
* allow verified batch rewrites on Windows ([bb84d23](https://github.com/InkyQuill/sedx/commit/bb84d239b7d312ab6ea70605951ad3cb735cb689))
* apply each changed input once regardless of context ([bdc5457](https://github.com/InkyQuill/sedx/commit/bdc5457b012fdf057263cbdbd7579880e0ffe11e))
* apply GNU quit output to SedX files ([49de799](https://github.com/InkyQuill/sedx/commit/49de7997500ef7969cfa5c28a1b46b8245327afa))
* apply streaming quiet print selections without substitutions ([25af0d8](https://github.com/InkyQuill/sedx/commit/25af0d8614121bd7fbfb9e1d73060cfef838116b))
* apply streaming quiet selections once per path ([9a5055f](https://github.com/InkyQuill/sedx/commit/9a5055f2dbafbbb54e20a29af7f347fa9bf674f1))
* **backup:** bind rollback payloads to their destinations ([0c08f24](https://github.com/InkyQuill/sedx/commit/0c08f2491b0d1eaa84e1eb123cade396b84d03fc))
* **backup:** bound metadata and configuration records ([e600dcb](https://github.com/InkyQuill/sedx/commit/e600dcb5941593442b5de6d9bd4c3959a65d8d27))
* **backup:** create private snapshots and store files ([715e80c](https://github.com/InkyQuill/sedx/commit/715e80c48f843fe9e0b77c0e48511249d42ca358))
* **backup:** explain recovery from an untrusted config ([1a81a01](https://github.com/InkyQuill/sedx/commit/1a81a017bb150da47725496331e87462d0df8eb7))
* **backup:** preserve long retention periods ([cf2d2c9](https://github.com/InkyQuill/sedx/commit/cf2d2c9b96d57a5098550c6747546a8cfd0d1a1f))
* **backup:** publish only complete archives ([ba30346](https://github.com/InkyQuill/sedx/commit/ba30346c455bc500db83588ae50940ecfd62091b))
* **backup:** read manually edited legacy timestamps ([929c416](https://github.com/InkyQuill/sedx/commit/929c416fdd1314970822b22862c9ac6ee6c7343a))
* **backup:** reconcile private backup tests with main ([910188c](https://github.com/InkyQuill/sedx/commit/910188c1e0c81da537de0e2c2f4e0b8f9dc6641d))
* **backup:** replace chrono with jiff ([e0e6280](https://github.com/InkyQuill/sedx/commit/e0e6280de22ff0c1fab5b2b2f550b051bda7370b))
* **backup:** restore repeated inputs from legacy archives ([4e2ab23](https://github.com/InkyQuill/sedx/commit/4e2ab23971b308f6b702429577508cf6ae4bb233))
* **backup:** skip incomplete timestamps during pruning ([8cdcd27](https://github.com/InkyQuill/sedx/commit/8cdcd27ad40ca5a5f83ce6f21159cf1a4df238ba))
* bind file operations to verified directories ([6b0ab97](https://github.com/InkyQuill/sedx/commit/6b0ab97291575782b5859da1c3cba19bf91ff5da))
* bound descriptors for staged script outputs ([1969f23](https://github.com/InkyQuill/sedx/commit/1969f23b5d3f4b80d8f9c2cc095040ee075f13ba))
* bound file descriptors for read-only quit output ([286ffa9](https://github.com/InkyQuill/sedx/commit/286ffa962e2c164f3d4fdd94ddb1473450695ff9))
* bound memory for streaming file reports ([c5b5c26](https://github.com/InkyQuill/sedx/commit/c5b5c26415ad1bc814dd18a0075464dbfe67ca95))
* bound prepared rewrite directory handles ([4689951](https://github.com/InkyQuill/sedx/commit/4689951d9a3ad0d1bd43aec2292746f2352e7034))
* bound resources for batch file edits ([494287f](https://github.com/InkyQuill/sedx/commit/494287f4124ea49203f8e1a213f076bb0c222c21))
* bound Unix directory handles when resolving parent steps ([11b2b78](https://github.com/InkyQuill/sedx/commit/11b2b78c27f9b7ca28d85d7e018a0a7829076e1d))
* bound verified rewrite staging to sealed length ([0a0038c](https://github.com/InkyQuill/sedx/commit/0a0038cbf7beabddb1020ad3e1bf953a558c3d62))
* clear streaming pattern space inside groups ([2dc86bd](https://github.com/InkyQuill/sedx/commit/2dc86bd4c77f2860cfb5b24c3bdb93f2575d1626))
* **cli:** clarify backup prune confirmation behavior ([db668d1](https://github.com/InkyQuill/sedx/commit/db668d1dcdb6a61763fe2ba76aeda52e4401b99f))
* close streaming print ranges and match the first line ([1965784](https://github.com/InkyQuill/sedx/commit/19657841b3696059b5b3f086e00572430eecfbf5))
* close streaming print ranges at their addressed boundary ([ee51109](https://github.com/InkyQuill/sedx/commit/ee511099c3c7b444a3c6991dfbf885f4f40a9313))
* close streaming ranges at effective endpoints and validate stdin addresses ([df265b4](https://github.com/InkyQuill/sedx/commit/df265b4b5f97de7f4d555a8e9c34188956a2798f))
* close streaming step changes at end of input ([68e7473](https://github.com/InkyQuill/sedx/commit/68e74730fb683fe9e7803bba6f36604f52c281c5))
* close streaming step changes within enclosing groups ([35a6581](https://github.com/InkyQuill/sedx/commit/35a65814a13e2e8bbf98158d1ded25b0b1b25591))
* **config:** preserve access during atomic saves ([49fc101](https://github.com/InkyQuill/sedx/commit/49fc101102699be50d0f1adc1077aefce220fdaa))
* **config:** preserve malformed settings during editing ([55a1f6f](https://github.com/InkyQuill/sedx/commit/55a1f6fbe62d37178ee6922ae3aade06cdff7dea))
* **config:** preserve size limits when merging atomic edits ([93f8f5a](https://github.com/InkyQuill/sedx/commit/93f8f5a46582a91d70f282ce746cf3b079516c87))
* **config:** retain owner access under default ACLs ([25614d9](https://github.com/InkyQuill/sedx/commit/25614d9e3360c16e1e28ae5ef6ba0a324336ccef))
* decode escaped newlines in sed text commands ([bd2052a](https://github.com/InkyQuill/sedx/commit/bd2052a915e70d9e520e23aeca3d4ff3fb10c995))
* decode sed command text escapes ([48fc09e](https://github.com/InkyQuill/sedx/commit/48fc09e66880c6ceb3ceedd0893803fff43b1ada))
* defer file-mode state creation until preparation succeeds ([c1df7ba](https://github.com/InkyQuill/sedx/commit/c1df7baf6af0ce50d56d836dc1dc0ea74dde9fa8))
* defer script file output in jobs batches ([7195ff7](https://github.com/InkyQuill/sedx/commit/7195ff77e0e86ce7a5c0e40242d731ea04f5082e))
* drain cron output while writing scheduler updates ([9765fed](https://github.com/InkyQuill/sedx/commit/9765fed25c88ac6f4d1089f1d18fcea2ada406e4))
* end quiet streaming cycles after change ([2a156ae](https://github.com/InkyQuill/sedx/commit/2a156ae6f5672ead168607b586312acecd770970))
* escape controls in invalid backup IDs ([8b9a9d3](https://github.com/InkyQuill/sedx/commit/8b9a9d305fae41bc02ed798211989a8411fc54c1))
* escape user controls in terminal reports ([6e4ff5c](https://github.com/InkyQuill/sedx/commit/6e4ff5c2121f1a67475f6fb3df0220134bf1810d))
* exclude restored CRLF lines from rewrite diffs ([d0cb5d7](https://github.com/InkyQuill/sedx/commit/d0cb5d7e17141446b01bb66247ad99323b33fa7f))
* execute nested groups in streaming rewrites ([30e2309](https://github.com/InkyQuill/sedx/commit/30e2309bd74cf873953d9f1797f1b378a5275803))
* flush pending LF on empty deferred reads ([38525aa](https://github.com/InkyQuill/sedx/commit/38525aa1ed797749f2b4237986a7b536c1622baf))
* follow GNU sed POSIX bracket marker scanning ([ad81b48](https://github.com/InkyQuill/sedx/commit/ad81b4888e91765c5cdeaf89ad7dfc3d59934fc1))
* **fuzz:** reject substitutions that write files ([6be6024](https://github.com/InkyQuill/sedx/commit/6be6024e7c3ae5e745b30db578cff9dc151bb305))
* guard interactive streaming selections against file changes ([4704d28](https://github.com/InkyQuill/sedx/commit/4704d28edf4207a1f517503c82b3f68760794108))
* handle benchmark interruptions through cleanup ([30351a2](https://github.com/InkyQuill/sedx/commit/30351a2a430a390b3eebbdc09acc4478ca48d7cd))
* handle stdout aliases of stdin script outputs ([46f5bea](https://github.com/InkyQuill/sedx/commit/46f5beaca47db6602ff5e503bc9edd76e69ad33e))
* honor cycle exits in streaming groups ([c3edcbc](https://github.com/InkyQuill/sedx/commit/c3edcbc5404167a29f9c52e4478b7361689f1e27))
* honor literal opening brackets in fallback ERE classes ([43f0cbd](https://github.com/InkyQuill/sedx/commit/43f0cbdc1613ddf302e7c832c6f65c061834ae22))
* isolate benchmark files and SedX state ([1224920](https://github.com/InkyQuill/sedx/commit/122492076cc7aefd21e2db228e0a008eee01f88e))
* isolate in-memory ranges by command position ([4b6da20](https://github.com/InkyQuill/sedx/commit/4b6da20e0dfe96dde59985e43419e08abe3f13e4))
* isolate mixed ranges within streaming groups ([5ab3122](https://github.com/InkyQuill/sedx/commit/5ab312274f538958d88d9836ca84ba867494fd7c))
* keep auxiliary output off JSON stdout ([78a133b](https://github.com/InkyQuill/sedx/commit/78a133b6be80de4d738f55b27b3b2b2680f468d8))
* keep benchmark temp files isolated during interruption ([de8aa43](https://github.com/InkyQuill/sedx/commit/de8aa431d59814ab8435764631627d197090dc6c))
* keep decoded substitution escapes literal ([9b5e3b3](https://github.com/InkyQuill/sedx/commit/9b5e3b36b88320b19e9bf998c47b2bf810bc4375))
* keep print results out of rewritten files ([fa3ff66](https://github.com/InkyQuill/sedx/commit/fa3ff66b7bb3174311cb4f4b66d2d44c7520ab5a))
* keep processing when a sed R source is inaccessible ([4550d70](https://github.com/InkyQuill/sedx/commit/4550d709a41949c74166f566e57e5f3779a64501))
* keep reported filenames out of file rewrites ([5a1b0b9](https://github.com/InkyQuill/sedx/commit/5a1b0b9969df7550a95a4974247f40abf344ecde))
* keep script file commands outside text arguments ([f4e7046](https://github.com/InkyQuill/sedx/commit/f4e70467a9ea85b47df85f12e8bf4be7a5d9a0b7))
* keep staged script outputs accessible under umask ([cfcea93](https://github.com/InkyQuill/sedx/commit/cfcea936b22f6288ac0ee3ceecfa948b7f4a4078))
* keep startup failures free of script output writes ([05fcdce](https://github.com/InkyQuill/sedx/commit/05fcdce88fef49e40bf792e1985b5170d117e6bb))
* keep streaming relative range boundaries fixed ([0c981d8](https://github.com/InkyQuill/sedx/commit/0c981d83efa5cd12bcf8a119af7fdeb5884cba38))
* locate repeat errors after regex class ranges ([d261d19](https://github.com/InkyQuill/sedx/commit/d261d19c46c461071dc37559afffa5095ec58b89))
* locate repeat errors after verbose regex escapes ([f69d749](https://github.com/InkyQuill/sedx/commit/f69d7499ab75961507363abb0d200923ba9ad7ff))
* **logging:** integrate atomic configuration edits from main ([8d46e03](https://github.com/InkyQuill/sedx/commit/8d46e03a807b3fb21aa11e636986eae71b8f57f0))
* **logging:** preserve log path API and line format ([25ca061](https://github.com/InkyQuill/sedx/commit/25ca061d9a7a15a34806142310da7476c6318d41))
* **logging:** resolve log paths without probe writes ([76edc9c](https://github.com/InkyQuill/sedx/commit/76edc9c4ee993fe293cdc0b5a6d8aac7a649ae29))
* match BRE and ERE against original input bytes ([b324c5e](https://github.com/InkyQuill/sedx/commit/b324c5ef8cdf4cd849e12fcafa3a91be43d22d26))
* match GNU sed auxiliary file buffering ([4d331b9](https://github.com/InkyQuill/sedx/commit/4d331b9ffae30eab116d1d790f3320fe820e2fe3))
* match GNU sed for negated step-start changes ([d6421cd](https://github.com/InkyQuill/sedx/commit/d6421cd662b0cc50c11fccce041a279bc057a75d))
* match GNU sed on early stdout pipe closure ([7dd74a3](https://github.com/InkyQuill/sedx/commit/7dd74a3f0e3b98b41d24097448a418e68f36fa52))
* match GNU sed text escapes at script boundaries ([7a5d54e](https://github.com/InkyQuill/sedx/commit/7a5d54e0e7253e31e3efd2e1d4c333d74dfd0eb8))
* **packaging:** pin verified SedX release sources ([026f929](https://github.com/InkyQuill/sedx/commit/026f929a064a4654295074fa430df3adafd87906))
* pair shifted substitution changes within diff blocks ([05ccb4e](https://github.com/InkyQuill/sedx/commit/05ccb4e69abd7af1a3c9836a49bb3a83c728f3db))
* parse flow commands and delimiter-aware groups ([a634eaa](https://github.com/InkyQuill/sedx/commit/a634eaa1506bc85ba18c3db8801142c1229120b4))
* parse slash substitutions after regex addresses ([797fded](https://github.com/InkyQuill/sedx/commit/797fded1a499fa4d55b229cc2be35772c3c8ad77))
* parse vertical tabs before escaped display width ([4eccfdb](https://github.com/InkyQuill/sedx/commit/4eccfdbcfda6b594c14d61943c9fe2656268f444))
* **parser:** check closing brace as joined substitution delimiter ([540cc44](https://github.com/InkyQuill/sedx/commit/540cc444b55f71761269410156038a2c537b1c5b))
* **parser:** detect joined substitutions across field separators ([0774c61](https://github.com/InkyQuill/sedx/commit/0774c611c9ccd26c392888b76c6189e89696b51a))
* **parser:** detect joined substitutions with letter delimiters ([3596bd8](https://github.com/InkyQuill/sedx/commit/3596bd8dd7d375b337521780f6b049a9831e8808))
* **parser:** detect legacy suffixes on joined substitutions ([105e67f](https://github.com/InkyQuill/sedx/commit/105e67fa436eebc6cc45006d84e4eefb5e732a03))
* **parser:** preserve braces in filenames and labels ([c39f9de](https://github.com/InkyQuill/sedx/commit/c39f9de4b053db22412386897de14bb8faa53adc))
* **parser:** preserve braces in top-level text commands ([0dffa00](https://github.com/InkyQuill/sedx/commit/0dffa008ddac89db8d62120906c45e517d170e01))
* **parser:** preserve legacy suffix before command boundaries ([26edc79](https://github.com/InkyQuill/sedx/commit/26edc7950f64988fc58b6c2732c2e71e67042e0c))
* **parser:** preserve legacy suffix before nested group closures ([3e7407d](https://github.com/InkyQuill/sedx/commit/3e7407d45d63f7d5c9a2b09c437aa804ed70fcdf))
* **parser:** preserve semicolons in braced arguments ([f83d50c](https://github.com/InkyQuill/sedx/commit/f83d50c415de2963a976786a2b7e4d0c5c63836b))
* **parser:** preserve whitespace delimiters and require command separators ([9183490](https://github.com/InkyQuill/sedx/commit/91834906a9fe45da882e8fdb850023d70ed9c659))
* **parser:** reject adjacent substitutions without a separator ([0510554](https://github.com/InkyQuill/sedx/commit/05105545b67fa2b3753db37e55c42ca9b3346e22))
* **parser:** reject commands joined to substitution flags ([febbd65](https://github.com/InkyQuill/sedx/commit/febbd65b00cfcbfa7b0464190c0a8812ff64d5ea))
* **parser:** reject incomplete substitutions joined without separators ([71cb417](https://github.com/InkyQuill/sedx/commit/71cb41700ccf07d752eebc272c8f6c08ad3094c2))
* **parser:** reject insert joined to substitution flags ([ac5b9bb](https://github.com/InkyQuill/sedx/commit/ac5b9bb602da3125c5c3d2b8bbf8ac42338458b7))
* **parser:** reject joined substitutions with unclosed patterns ([20000bf](https://github.com/InkyQuill/sedx/commit/20000bfb2215541c0cea359342eaf6cd4e89e5b9))
* **parser:** reject malformed addresses after substitutions ([dbc6f74](https://github.com/InkyQuill/sedx/commit/dbc6f74c8d3c2c38d58eff8d83385c45ce828b67))
* **parser:** require separators before addressed substitutions ([4ba7560](https://github.com/InkyQuill/sedx/commit/4ba756080d873d4593f3f0a0737be6efad87c5c0))
* **parser:** validate adjacent commands before splitting substitutions ([f54b3e6](https://github.com/InkyQuill/sedx/commit/f54b3e6165d210733271a66c5c1720fccba6eb67))
* pass beta and Windows Clippy checks in the pre-push hook ([5416241](https://github.com/InkyQuill/sedx/commit/54162419e3abd3df886fd6488f16e3a15c814f63))
* preserve batch errors and budget replacement growth ([a9b398e](https://github.com/InkyQuill/sedx/commit/a9b398eefa8fabd416da6a26a2f11c4e19f49962))
* preserve BRE class members and ranges in the Rust backend ([42402ca](https://github.com/InkyQuill/sedx/commit/42402ca2f0895f0fdefd58eb8b0dfac714c76a0c))
* preserve BRE class ranges with a hyphen delimiter ([56b966c](https://github.com/InkyQuill/sedx/commit/56b966cfaa15e1676ddc5930cbba87b241b634d8))
* preserve BRE literals across substitution delimiters ([3ae79d9](https://github.com/InkyQuill/sedx/commit/3ae79d99f5f5481e719c39bc181fdfeba0ffb0e6))
* preserve capture boundaries at escaped delimiters ([59f3e94](https://github.com/InkyQuill/sedx/commit/59f3e94d5856475cfe5cad2cda6f1f6da51eec11))
* preserve CLI input names in filename output ([7e5a48d](https://github.com/InkyQuill/sedx/commit/7e5a48d62bde912bfa471965903406ac9995693e))
* preserve complete sed read filenames ([4d1f730](https://github.com/InkyQuill/sedx/commit/4d1f730ae2697cc465f4562f710e99964c9c7f00))
* preserve completion setup in compound profile lines ([eb7e5da](https://github.com/InkyQuill/sedx/commit/eb7e5da76c06a67117ff4f8b02797320b5da5016))
* preserve deferred output order in file previews ([920ecd5](https://github.com/InkyQuill/sedx/commit/920ecd58594dc03acf1c1fd5976a7e5bb95d5b0c))
* preserve destination group in streamed batch edits ([1cce610](https://github.com/InkyQuill/sedx/commit/1cce610cbf86d5ab79aea6e4bcdd7238b65e754f))
* preserve equivalent completion profile entries ([3efbcc0](https://github.com/InkyQuill/sedx/commit/3efbcc059922ebf5c606797282513b43d3e8d880))
* preserve escaped ampersands after dollars ([9dddc5f](https://github.com/InkyQuill/sedx/commit/9dddc5f48b0bdea04df349ad1bba607e091816e0))
* preserve explicit file output with sedx -n ([5b6fc9d](https://github.com/InkyQuill/sedx/commit/5b6fc9d60f548544cd78bf86dd8c939d3abc2234))
* preserve explicit prints in streaming quiet mode ([ffaac4b](https://github.com/InkyQuill/sedx/commit/ffaac4bd4a3075d945ab52f0debf3349bd21f0e1))
* preserve file JSON on apply failures ([b1ead39](https://github.com/InkyQuill/sedx/commit/b1ead39ec1ec4ad0c0b370f06672fcab8134d6a7))
* preserve file JSON on startup failures ([6ea2a30](https://github.com/InkyQuill/sedx/commit/6ea2a305c4b6266e1d06e4662ccfe14c5dc9295b))
* preserve files when quit discards queued output ([0e4300a](https://github.com/InkyQuill/sedx/commit/0e4300a6838991c36f2fc1165365d763086a547c))
* preserve files when quit executes no edits ([59d9d6f](https://github.com/InkyQuill/sedx/commit/59d9d6f88b7c87300d6ae86e03b0c19deef8df69))
* preserve GNU inline comment boundaries in default mode ([ce57280](https://github.com/InkyQuill/sedx/commit/ce57280957a3922512ee8063ec5a6bb3c33494f6))
* preserve guarded and multiline completion setup ([02ad3bb](https://github.com/InkyQuill/sedx/commit/02ad3bbad1fa6144a364dad8ae5680347a40d189))
* preserve guarded shell completion setup ([af7b8be](https://github.com/InkyQuill/sedx/commit/af7b8beb458ea36ded88342d75d7ba4b8655167f))
* preserve inline shell completion setup ([4c422c2](https://github.com/InkyQuill/sedx/commit/4c422c297f096323b30ec20563436e98f18cdcde))
* preserve JSON on script output flush failure ([5e6b173](https://github.com/InkyQuill/sedx/commit/5e6b1734e646844c53b524a6203dd1b5b1b5f889))
* preserve JSON stdout for streaming print ([75b7fcc](https://github.com/InkyQuill/sedx/commit/75b7fcc26fd0845afbb7146b33c267744967a8bc))
* preserve line origins after joined appends ([2850911](https://github.com/InkyQuill/sedx/commit/2850911eb2a772b1aee352bde0c2a29a7047ad96))
* preserve listing wraps and escape regex suggestions ([9d687a8](https://github.com/InkyQuill/sedx/commit/9d687a88e4575619296e18445b38b5845c78b3d7))
* preserve literal dollars before numbered captures ([662f69d](https://github.com/InkyQuill/sedx/commit/662f69dafa08da6ee693397b8d76d9a381628f32))
* preserve literal opening brackets in BRE classes ([b40025d](https://github.com/InkyQuill/sedx/commit/b40025d2e4a171d1f7364adc9c382e524d9f60d6))
* preserve negated and last-line streaming ranges ([9211f76](https://github.com/InkyQuill/sedx/commit/9211f76f3174268c29257aaba5a4f3aaac192fe4))
* preserve negated streaming selections with disk-backed JSON diffs ([c64a516](https://github.com/InkyQuill/sedx/commit/c64a516879d09296adf240b7f58cd1acc01d9fef))
* preserve operand error order and budget line records ([667bc89](https://github.com/InkyQuill/sedx/commit/667bc8940eac5486ee6824d6b1344b72500b51b7))
* preserve operand error order with external writes ([cd7ac44](https://github.com/InkyQuill/sedx/commit/cd7ac440ec63e78b2add6fd02a7f8287ac801955))
* preserve preview origins and deferred separators ([7a6cd69](https://github.com/InkyQuill/sedx/commit/7a6cd69168826a5d9eafb979d7d86d5dd98068a2))
* preserve quiet file selection with escaped display ([5b4a36c](https://github.com/InkyQuill/sedx/commit/5b4a36c4e71f3073510ef2fe6954e989b6b8a4fc))
* preserve quiet input line origins across cycle exits ([c3a7dce](https://github.com/InkyQuill/sedx/commit/c3a7dce01a6507d5d10fabe118dc129464813d3f))
* preserve quiet inputs after empty auxiliary reads ([b14a2b5](https://github.com/InkyQuill/sedx/commit/b14a2b55e28da1d93c10335edc386ce425497ada))
* preserve quiet rewrites with escaped display ([2baa31b](https://github.com/InkyQuill/sedx/commit/2baa31b33dc230534de52b01c783f3eb38461bdd))
* preserve quit output order and report multiline replacements ([c363dcc](https://github.com/InkyQuill/sedx/commit/c363dcc3a0d4eaab5ea43b775d14c16471eb0477))
* preserve ranged text and auxiliary file effects ([d0436b2](https://github.com/InkyQuill/sedx/commit/d0436b220f63380b6790f9a17deae84979a0442d))
* preserve record bytes and output provenance ([fd5d68d](https://github.com/InkyQuill/sedx/commit/fd5d68d40d11118af396ae5113a472dad27bf71e))
* preserve record origins through partial cancellation ([692fdac](https://github.com/InkyQuill/sedx/commit/692fdac8b544d7998c3b5e99bd173db43ecf62db))
* preserve repeat error positions across whitespace and class comments ([2cd5bc2](https://github.com/InkyQuill/sedx/commit/2cd5bc2e3f8542c2b81e3da954280b7c3b0aea02))
* preserve rollback arguments and FileDiff compatibility ([61ae737](https://github.com/InkyQuill/sedx/commit/61ae737dc1da41aaf9ea041b320624349aac65dd))
* preserve script outputs on streaming stdin errors ([e2ce1a8](https://github.com/InkyQuill/sedx/commit/e2ce1a8a113deca9db0863722cf2d038546b2779))
* preserve script reads and clean up bound rewrites ([3ea2b1c](https://github.com/InkyQuill/sedx/commit/3ea2b1c08e26fa5a04150caf825e3e8f24d43b03))
* preserve script source argument order ([2a2ec54](https://github.com/InkyQuill/sedx/commit/2a2ec546405b5125b622f50b4a96bbab61111f35))
* preserve script source boundaries in sed text commands ([f6d222d](https://github.com/InkyQuill/sedx/commit/f6d222dc4440d7055c48fe6c49abacf99e9a2884))
* preserve script write names and flush order ([d29e8aa](https://github.com/InkyQuill/sedx/commit/d29e8aa93266a3c10d87c78d6b898cdbefab3f65))
* preserve script-generated carriage returns in streaming rewrites ([cf51840](https://github.com/InkyQuill/sedx/commit/cf5184030b2572f2baf6ccd6f712a638a39ab888))
* preserve sed regex history across files ([1b2fe37](https://github.com/InkyQuill/sedx/commit/1b2fe374d061155e1407fd78e2407f0ec7c15597))
* preserve selected source lines across cycle exits ([7f437ad](https://github.com/InkyQuill/sedx/commit/7f437ad82e6f4362eacbdf427e7e4711d9f29c29))
* preserve shell arguments in file diagnostics ([94738cc](https://github.com/InkyQuill/sedx/commit/94738cc03ddafce83ac9f6488683f6ba3d5651e3))
* preserve significant bytes before sed inline comments ([f91460f](https://github.com/InkyQuill/sedx/commit/f91460fb3dd455c7ddebbe31fb5f616f9552097c))
* preserve source lines for adjacent substitutions ([7c5d5e7](https://github.com/InkyQuill/sedx/commit/7c5d5e791669fc517c16aeb3c17cd9c27644e390))
* preserve source lines in negated step change previews ([08f2470](https://github.com/InkyQuill/sedx/commit/08f2470fb2255e19e1f85291b9a419528833de2f))
* preserve split Bash completion guards ([2e8477a](https://github.com/InkyQuill/sedx/commit/2e8477ade2623ca33796f1ced550b70a8c728749))
* preserve staged script output path semantics ([1735fe3](https://github.com/InkyQuill/sedx/commit/1735fe33d4141550b2ec786debbac0a024e68cff))
* preserve stdin output before missing regex errors ([f20a549](https://github.com/InkyQuill/sedx/commit/f20a549be70e42fa6c9025e76476ba85b433dcfb))
* preserve stdin script writes when stdout fails ([60c6cff](https://github.com/InkyQuill/sedx/commit/60c6cff90e0c857b1b2c1e319e95736b45d4cae9))
* preserve streaming line origins after joined appends ([6d8729c](https://github.com/InkyQuill/sedx/commit/6d8729c5ae10649b3d83256a120a2e14f066d505))
* preserve streaming print selections for mixed range endpoints ([9133743](https://github.com/InkyQuill/sedx/commit/9133743477d956e827dde931083bc139f9272210))
* preserve streaming ranges with identical regex endpoints ([91403a9](https://github.com/InkyQuill/sedx/commit/91403a9bed6c2d2dfba1a5cff085ad7018b86b97))
* preserve substitute escapes and ordered cycle output ([ddcc14d](https://github.com/InkyQuill/sedx/commit/ddcc14ded947bf23e185eec676f75bf0d8093021))
* preserve substitution output order and append line numbers ([2832f9a](https://github.com/InkyQuill/sedx/commit/2832f9aac2c15f9115ab79644e3d5634c4fa5299))
* preserve substitution print snapshots in streaming edits ([607715c](https://github.com/InkyQuill/sedx/commit/607715c2d9d53024d73696aecc506c1a5c69b56f))
* preserve the in-memory file processor API ([83337fa](https://github.com/InkyQuill/sedx/commit/83337fae00e3faa66e717d25f9da8a5cc7452bd0))
* preserve tracked shell completions ([89b71a9](https://github.com/InkyQuill/sedx/commit/89b71a94214ef3ee5c872b354cde5e8eed3c1428))
* preserve unchanged file endings on quit ([7a5c597](https://github.com/InkyQuill/sedx/commit/7a5c597824b522859f05700d56c201f68e9a1972))
* preview streaming quiet print rewrites ([a692ea2](https://github.com/InkyQuill/sedx/commit/a692ea2075060b77eac10c929e5271806d3a2102))
* propagate GNU quit exit codes ([bed54d0](https://github.com/InkyQuill/sedx/commit/bed54d0729fa18e3997d53f00926891f91b5c664))
* protect files during interrupted backup restore ([a6091fa](https://github.com/InkyQuill/sedx/commit/a6091fa797f854572c99efdecedd770987f47845))
* protect input files from script output truncation ([9500ebd](https://github.com/InkyQuill/sedx/commit/9500ebdcb4de4fa2a719e59270244fd73c8e39b5))
* protect positional inputs when quitting early ([788559e](https://github.com/InkyQuill/sedx/commit/788559edb935d983b1269f7ceb954e06fc545d48))
* publish Windows rewrites by handle and resolve macOS system aliases ([de6e286](https://github.com/InkyQuill/sedx/commit/de6e286555b0aa9221a8b8b0d758b38578fc47ac))
* read script write filenames through line end ([86cf9de](https://github.com/InkyQuill/sedx/commit/86cf9de1649e5e5d72cac9e6e831a2dd2c16f348))
* recheck edit snapshots after syncing replacements ([55f9725](https://github.com/InkyQuill/sedx/commit/55f97256937493739beae9b195a8efcf16956b0f))
* recognize existing shell completion setup ([37343df](https://github.com/InkyQuill/sedx/commit/37343dfc72f9c291a8bcb82ab2a3f089264a8145))
* reconcile streaming reports with main ([44c1c46](https://github.com/InkyQuill/sedx/commit/44c1c4643f100168fe34fd58481895768c07cf8a))
* reconcile streaming stdin with main ([3eca302](https://github.com/InkyQuill/sedx/commit/3eca3027d42326342a1fd5788f99999481a4053f))
* reconcile verified rewrite I/O with main ([f0a9bb2](https://github.com/InkyQuill/sedx/commit/f0a9bb2a0e7555a1f5620d110c5a90af7eb2ed5a))
* recover unreadable backup targets and interrupted journals ([b777337](https://github.com/InkyQuill/sedx/commit/b7773371856a4ebbbb6e1a078534c285a7afb9fc))
* reject ambiguous backup ID prefixes ([10bb0d3](https://github.com/InkyQuill/sedx/commit/10bb0d3d4824770cf8a863a38f92f9dacdee4540))
* reject bare CR after substitution ([6344fa3](https://github.com/InkyQuill/sedx/commit/6344fa3ce1216721b1c0b2aad2a7d692cbb7159b))
* reject invalid regex addresses in file mode ([0923d96](https://github.com/InkyQuill/sedx/commit/0923d9698c8dfc77a604b3df14162a9e7e30aae7))
* reject missing text at script file EOF ([9f6a15a](https://github.com/InkyQuill/sedx/commit/9f6a15adfe9b7534f12d00b34bb9f4dc510b90d3))
* reject symlinks in file edits and script I/O ([d6fab6f](https://github.com/InkyQuill/sedx/commit/d6fab6f7091010cb0cb981d369e808e73a2f5c27))
* reject Unicode separators after sed label operands ([ca2230d](https://github.com/InkyQuill/sedx/commit/ca2230d42fbe1b97830b68d40a768e6cc62c88ea))
* reject unterminated POSIX bracket elements ([c364964](https://github.com/InkyQuill/sedx/commit/c3649646a327c80c62af1bbaaf9ae6af9aaaf757))
* release rewrite spools after interrupted edits ([a01ec3b](https://github.com/InkyQuill/sedx/commit/a01ec3b1bd125d8d49cd74aea2fa1e050794026b))
* remove the GNU sed branch label length limit ([a3d8ce6](https://github.com/InkyQuill/sedx/commit/a3d8ce6f823aed76257b119cd6ab0c987d5bd782))
* replace hard-linked edit operands consistently ([ba87b6f](https://github.com/InkyQuill/sedx/commit/ba87b6fbe8fb73ff886dbe76e58c9898443f4a59))
* replace the final selected line in bounded step ranges ([093c501](https://github.com/InkyQuill/sedx/commit/093c501e6edce9783a6f84573e90ff8a575a6a18))
* report destinations for script write errors ([ae826f5](https://github.com/InkyQuill/sedx/commit/ae826f5daa146660e78f9515fa1794ea0b2f5044))
* report input filename in memory mode ([e1b2933](https://github.com/InkyQuill/sedx/commit/e1b2933687df257b9f1693f7826145283cb1a327))
* report missing input paths with trailing separators ([6c847a3](https://github.com/InkyQuill/sedx/commit/6c847a3176873444b8011281c7ccbfd96df2283b))
* report native regex compilation memory exhaustion ([a4acff8](https://github.com/InkyQuill/sedx/commit/a4acff822686d1812d3982b7ad98511af026cae6))
* report protected input preparation failures as JSON ([bcc2493](https://github.com/InkyQuill/sedx/commit/bcc249367a73df5ad57563b4f145d1541855656d))
* report range replacements at output line positions ([2bd9dfe](https://github.com/InkyQuill/sedx/commit/2bd9dfee27ba38728770f6597760d5b0a8d982a2))
* report read-only quit output separately from file edits ([48d6591](https://github.com/InkyQuill/sedx/commit/48d6591992de8c3dca4d2b6feff855f64314daec))
* report rejected store links and make path assertions portable ([f681b76](https://github.com/InkyQuill/sedx/commit/f681b7680d67a13776a0248aa30204c44a2a02b8))
* report streaming appends at their output line ([8dcaa62](https://github.com/InkyQuill/sedx/commit/8dcaa628f84a71d30c528027b54df3db3fdc6ca0))
* report streaming insert and change output positions ([5042bd6](https://github.com/InkyQuill/sedx/commit/5042bd687d117a9c9b14fcfceefb42138c918811))
* report streaming substitution prints in command order ([c553b5d](https://github.com/InkyQuill/sedx/commit/c553b5dca253580362509684d2caf9665ff7d005))
* report streaming substitutions at output line positions ([a6d15c6](https://github.com/InkyQuill/sedx/commit/a6d15c65305e5a158023cf12add4456a2cbbd088))
* reserve positional inputs before creating script outputs ([0ed8ac1](https://github.com/InkyQuill/sedx/commit/0ed8ac1462d8a25965c480cfb05c0058da82a4c4))
* reset substitution state after n and N ([72fdfcf](https://github.com/InkyQuill/sedx/commit/72fdfcf9539c4ee768d6c580ab03340dfae3ecd4))
* resolve Clippy warnings blocking documentation QC ([3f8e409](https://github.com/InkyQuill/sedx/commit/3f8e409e3df3fcde9034bb65f1ef2f3edf2769b7))
* resolve sed branch labels before processing input ([4603d55](https://github.com/InkyQuill/sedx/commit/4603d556f24e67ec2cbbb4d8bbce06e36ec75009))
* respect closing addresses for streaming changes opened at EOF ([a670a9b](https://github.com/InkyQuill/sedx/commit/a670a9b80efe918224bdec11c52091a0b763279b))
* respect file access during edits and backup restore ([5539582](https://github.com/InkyQuill/sedx/commit/55395823853a89836efe5bc507a7320f40e06d91))
* respect GNU sed label boundaries before comments ([59a9b14](https://github.com/InkyQuill/sedx/commit/59a9b148eb8789d99b15f155375adad1b6f26047))
* respect inline text lead-in in sed script files ([3211b44](https://github.com/InkyQuill/sedx/commit/3211b44c1755b402883a51bb391ec5549731ca1a))
* respect numeric ends of streaming step ranges ([c3e9d62](https://github.com/InkyQuill/sedx/commit/c3e9d6211eabca3ab6bc66a535b20b3b6ee9ae10))
* respect read access to staged script outputs ([1c8961f](https://github.com/InkyQuill/sedx/commit/1c8961f3a0d0721db37cb9ca537314d905ecc15b))
* restore beta Clippy for streaming writes ([3ee5ddd](https://github.com/InkyQuill/sedx/commit/3ee5dddf5a936b47ad02d9dd1f0c458e37ec1d6a))
* resume backup restores across hardlinked targets ([4de953e](https://github.com/InkyQuill/sedx/commit/4de953ed397b63b02b77006c9922d58d5c759be4))
* return failure for invalid file regex ([03f8216](https://github.com/InkyQuill/sedx/commit/03f8216b508199dcbd936e42bdb672c0eca74a48))
* return failure for missing input operands ([def6c8d](https://github.com/InkyQuill/sedx/commit/def6c8dc689934171ddc7f57a9d13d61ad0f35a5))
* reuse the previous regex in modern mode ([2401ba0](https://github.com/InkyQuill/sedx/commit/2401ba086c2052a0d554e67ce4c0e84e7e10698e))
* revoke temporary restore access before archive validation ([bed9e91](https://github.com/InkyQuill/sedx/commit/bed9e91731ffc6e9a6cf4109cf384750f5632323))
* scan invalid regex quantifiers in linear time ([0e00fa9](https://github.com/InkyQuill/sedx/commit/0e00fa99cdb55d2457c429deeae5c1d6d70c02f4))
* share GNU sed address transitions across processors ([dc01e8e](https://github.com/InkyQuill/sedx/commit/dc01e8e2abd7d9693415beec1beb52b8990cea13))
* simplify streaming rewrite change detection ([dd5e3ba](https://github.com/InkyQuill/sedx/commit/dd5e3ba5b0f28e786a2a6a4047bb8392413823ac))
* skip unreadable r sources ([e5a79eb](https://github.com/InkyQuill/sedx/commit/e5a79eb53ecb8e09e7288c1be750995b6f32c842))
* stage auxiliary outputs during file JSON preparation ([c031aa1](https://github.com/InkyQuill/sedx/commit/c031aa17f1496a30cf471ec4172bd8f8ddc65a00))
* stage script writes before interactive approval ([af68077](https://github.com/InkyQuill/sedx/commit/af68077a16ca795e8ad66b6c7010d7ddebe23853))
* stop delimited fields at script source boundaries ([85364b9](https://github.com/InkyQuill/sedx/commit/85364b951b6481b3c43716f10a11f51e16dcf1df))
* stop labels and filenames at script source boundaries ([fe6e5de](https://github.com/InkyQuill/sedx/commit/fe6e5de538f80c81808087570fc619f774ca675b))
* stop quiet streaming commands at grouped EOF ([0fb115b](https://github.com/InkyQuill/sedx/commit/0fb115bbfd59f895abbc434b583d485ef06d3010))
* stop streaming quiet prints at delete and quit ([91d21b2](https://github.com/InkyQuill/sedx/commit/91d21b28c514a2d42723785342d822a9bb06ec78))
* stream compatible stdin scripts before EOF ([f88fa96](https://github.com/InkyQuill/sedx/commit/f88fa9604b1d7d2c52cb1a92e2d0a4805dff6c65))
* support Rust 1.88 and use the macOS atomic swap flag ([4b7d37d](https://github.com/InkyQuill/sedx/commit/4b7d37d24509c1aeb68fea69721c39f5453f5bed))
* terminate libc regex search buffers ([802681e](https://github.com/InkyQuill/sedx/commit/802681e1e00e01263fa3c4d4b4d9734c20b197c7))
* **tests:** gate read filename checks on GNU sed execution ([7bc026c](https://github.com/InkyQuill/sedx/commit/7bc026c124efb263bec0da6bd6016ceac3439aa4))
* track streaming regex ranges per command ([c3acc73](https://github.com/InkyQuill/sedx/commit/c3acc733375e30ceb8ab1b9accd85113a1c69088))
* update Rust dependencies and migrate to Release Please ([66c5af9](https://github.com/InkyQuill/sedx/commit/66c5af93f96b0e92a9de4ff2c93285a90c0ecaca))
* use effective range ends for in-memory change ([c7e3b1d](https://github.com/InkyQuill/sedx/commit/c7e3b1d1044f96f62b31a51b1eed0964399a2fc6))
* use locale character boundaries for sed transliteration ([cb3274b](https://github.com/InkyQuill/sedx/commit/cb3274be9724b6c058741bffc1c514086a0c8cfa))
* validate backup store trust before restore ([746a0a6](https://github.com/InkyQuill/sedx/commit/746a0a6e9f0a972c0caedbf40fd2b9853570e0d3))
* validate captures when a sed address first needs them ([0f18a27](https://github.com/InkyQuill/sedx/commit/0f18a27876871afb722d2dc5eb891eb388bfa76d))
* validate file substitution patterns before processing ([0a64181](https://github.com/InkyQuill/sedx/commit/0a64181f3126a680e00d6856876f8b1aab322f04))
* validate POSIX elements in fallback BRE classes ([5edcb19](https://github.com/InkyQuill/sedx/commit/5edcb19e8e9beac8ecec6666272c99565808e598))
* validate sed regex fields and replacement captures ([41fbd70](https://github.com/InkyQuill/sedx/commit/41fbd70f459bef43b30462bbf9d32164d26e463c))
* validate staged script output directories and report partial writes ([a8da717](https://github.com/InkyQuill/sedx/commit/a8da7174b5c47f97fea9d54862cd852c174565af))
* validate substitution flags and expand captures across regex flavors ([f96eeab](https://github.com/InkyQuill/sedx/commit/f96eeab5346106f67a645a31457532dbb1439d61))
* verify staged script output snapshots ([f627e3d](https://github.com/InkyQuill/sedx/commit/f627e3dc6eb3599ea0dab9222b6cd5c0eda48f88))
* verify unreadable hardlinks during backup restore ([418e2bd](https://github.com/InkyQuill/sedx/commit/418e2bdfda44247bf8104981a401607a999580ea))


### Performance Improvements

* **backup:** reuse inventory after snapshot publication ([02c0811](https://github.com/InkyQuill/sedx/commit/02c081159dd92ba0e1aeb75049c7d0b3e725d7ed))
* index script caches and map ASCII transliterations in place ([fc39647](https://github.com/InkyQuill/sedx/commit/fc3964795ef8ee07ab31d9bd5bfa7f7256eaea56))
* reduce in-memory processor allocations ([102b784](https://github.com/InkyQuill/sedx/commit/102b784e0e496541005fae1e057b06a6868d15cd))
* reduce scratch write reservation overhead ([8368015](https://github.com/InkyQuill/sedx/commit/836801513f4742ef93c4eae7f9abdfb8c1a700ed))
* reduce streaming record copies ([2e9424f](https://github.com/InkyQuill/sedx/commit/2e9424f217ca85a4ecc06c6736ef387fe283ebc3))
* reduce verified rewrite and backup reads ([811568c](https://github.com/InkyQuill/sedx/commit/811568cdff687a140382751a0c692e7e4019b24b))
* reuse regex and replacement preparation ([38d2fac](https://github.com/InkyQuill/sedx/commit/38d2face930809c9d79352d6db1cf83d618fd92b))
* reuse streaming line buffers and skip captures for literal replacements ([0ac6f76](https://github.com/InkyQuill/sedx/commit/0ac6f765806d6cb4c6f8bef03f7c7c1b3c70212c))
* share immutable file preparation commands ([0e65f74](https://github.com/InkyQuill/sedx/commit/0e65f74ec33d2d24cce65e9fc6bdcccbb4c824d5))
* skip edits beyond the last source anchor ([387a9c3](https://github.com/InkyQuill/sedx/commit/387a9c3bf826bb76c12a99f74ba31b44647f2fc6))
* streamline scratch storage, reports and backup preparation ([f894922](https://github.com/InkyQuill/sedx/commit/f894922f93432d3425443342d8d079f30abd106b))

## [1.2.0] — 2026-04-19

### Added
- Claude Code skill `prefer-sedx-over-sed` with one-liner installer (`contrib/claude-skill/`)
- Gzip-compressed backups (~5× smaller on typical text) with backward-compatible restore of legacy uncompressed backups
- `make check-windows` target + wiring into `make check-ci` for local Windows cross-lint

### Changed
- Removed scaffolding that doesn't fit a Rust CLI: `Dockerfile`, `.dockerignore`, `justfile` (Makefile is the sole build runner), `scripts/package.sh` (cargo-dist owns this), `docs/ROADMAP.md` + `docs/PRODUCTION_ROADMAP.md` (stale pre-1.0 docs), `TEST_SUITE_SUMMARY.txt`

### Fixed
- Release workflow matrix hung forever on v1.1.0 waiting for retired GitHub runner images (ubuntu-20.04, macos-13, windows-2019); pinned cargo-dist matrix to current runners in `[workspace.metadata.dist.github-custom-runners]`

## [1.1.0] — 2026-04-19

### Added
- Implement Windows get_disk_space via windows-sys
- Honor SEDX_HOME env var for portable test isolation
- Support address ranges (2,3c\TEXT) like GNU sed


### Changed
- Drop windows-test cfg guard + clean stale comments
- Share check_disk_space_for_backup across platforms
- Drop unused PatternRangeState variants
- Tighten phase-2 comment + add escaped-slash regression test
- Emit command::Command directly from sed_parser
- Sweep speculative #[allow(dead_code)] markers
- Delete unused format_preview + FileChange
- Drop dangling module references in lib.rs and main.rs
- Simplify recently-touched code on fix/correctness-bugs


### Fixed
- Resolve Windows-only clippy errors
- Recurse into Group for read-only command detection
- Print pattern space on EOF instead of silently dropping
- Suppress 'no backup' warning for read-only expressions
- Don't write files for read-only expressions
- Apply pattern-address skip to r/w/R/W parsers
- Correct is_inside_pattern_address for path args
- Consolidate backref conversion in Parser::convert_replacement
- Dispatch file-I/O before the s/ marker check
- Follow symlinks on edit (write to target, not link)
- Preserve file permissions across atomic write
- Route non-line-address i/a/c to in-memory path; eliminate silent no-op
- Strip leading newline from i/a/c text (multi-line form)
- Dispatch i\/a\/c commands before per-character last-char checks


## [1.0.0] - 2026-02-25

### Added
- **Flow control commands**: Labels (`:label`), unconditional branch (`b`), conditional branch (`t` - if substitution made), inverse branch (`T` - if NO substitution)
- **File I/O commands**: Read file (`r`), read line (`R`), write file (`w`), write first line (`W`)
- **Additional commands**: Print line number (`=`), print filename (`F`), clear pattern space (`z`)
- **Multi-line pattern space commands**: Next line (`n`), append next line (`N`), print first line (`P`), delete first line (`D`)
- **Quit without printing**: `Q` command
- **Script file support**: `-f`/`--file` flag for reading sed scripts from files
- **Multiple expressions**: `-e`/`--expression` flag for multiple sed expressions
- **Quiet mode**: `-n`/`--quiet`/`--silent` flag to suppress automatic output
- **Numbered substitution**: `s/old/new/N` flag to replace Nth occurrence only
- **Print-on-substitution**: `s/old/new/p` flag to print line if substitution was made
- **Escape sequences**: `\n`, `\t`, `\r`, `\\`, `\xHH`, `\uHHHH` in replacement strings
- **Streaming mode**: Process 100GB+ files with <100MB RAM
- **Sliding window diff**: Context-aware diffs for large files
- **Pattern ranges with state machine**: `/start/,/end/` with proper state tracking
- **Hold space operations**: `h`, `H`, `g`, `G`, `x` commands in streaming mode
- **Command grouping**: `{...}` with range support in streaming mode
- **Cycle-based execution**: Proper sed-like execution cycle for flow control
- **Comprehensive backup management**: `sedx backup` subcommands (list, show, restore, remove, prune)
- **Configuration file**: `~/.sedx/config.toml` for persistent settings
- **Disk space checking**: Pre-backup validation with configurable thresholds
- **Stdin/stdout pipeline support**: Full Unix pipeline compatibility

### Changed
- **Default regex flavor**: Now uses PCRE (Perl-Compatible Regular Expressions) instead of ERE
  - Groups: `(foo|bar)` instead of `\(foo\|bar\)` (BRE) or `(foo|bar)` (ERE)
  - Backreferences: `$1`, `$2` instead of `\1`, `\2` (use `-B` for BRE compatibility)
- **Architecture**: Migrated to unified cycle-based execution model
  - All commands now execute through proper sed cycles
  - Better compatibility with GNU sed for complex scripts
- **Backup optimization**: Skip backup creation for read-only commands

### Fixed
- Single-line address range bug (e.g., `2p` now works correctly)
- N command EOF handling (no extra newlines)
- P command newline handling (only prints when newline present)
- `-e` flag now properly handles file arguments
- `d` command now works without explicit address (defaults to all lines)

### Security
- Unsafe blocks in disk_space.rs now documented with safety comments

### Known Limitations
- `y` command (translate characters) - not implemented
- `l` command (list lines escaped) - not implemented
- `e` command (execute shell) - not implemented
- Unicode pattern matching has character boundary issues
- Pattern ranges with flow control commands (`/start/,/end/b`) not supported by parser

## [0.2.6-alpha] - 2026-01-10

### Added
- Cycle-based architecture for proper sed execution
- Full address resolution (line, pattern, range, negated, relative, step)
- Multi-line pattern space support (n, N, P, D commands)
- Q command (quit without printing)
- Script file parsing with shebang support

## [0.2.2-alpha] - 2026-01-10

### Added
- Phase 4 essential sed compatibility features
- `-n` flag (quiet mode)
- `-e` flag (multiple expressions)
- `-f` flag (script files)

## [0.2.1-alpha] - 2026-01-10

### Added
- CLI flags and backup management
- Disk space checking for backups
- Backup optimization for read-only commands

## [0.2.0-alpha] - 2026-01-10

### Added
- Phase 1 complete: Stream processing foundation
- 11 chunks of streaming implementation
- Constant memory processing for large files
- Sliding window diff generation

## [0.1.0] - Initial Release

### Added
- Basic sed commands: s (substitution), d (delete), a (append), i (insert), c (change), p (print), q (quit)
- Hold space operations: h, H, g, G, x
- Command grouping with {...}
- Address types: line numbers, patterns, $ (last line), negation with !
- Address ranges: /start/,/end/ and 1,10
- Automatic backups before modifications
- Dry-run mode (--dry-run)
- Interactive mode (--interactive)
- Rollback functionality (sedx rollback)
- Colored diffs
- Backup history (sedx history)
- Regex flavor support (PCRE, ERE, BRE)
- BRE to PCRE auto-conversion
