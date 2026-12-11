# CI and releases

The rule (the user, 2026-10-30): **main never breaks.** dev may break
(merge early, fix forward); main moves only to a commit that passed every
check below. A release is a tag on main.

## Lanes

Everything that decides a merge to main runs on **GitHub's hosted
runners** (public repository: free; 4 vCPUs, 16 GB, 6 h a job, 20 jobs at
once). The clusters (mc, accl) are for development and measurement only;
no merge waits on them.

| lane | workflow | runs on | what |
|---|---|---|---|
| checks | `checks.yml` | every push to dev and main, every pull request | fmt, clippy -D warnings, the wasm builds, the viewer's bundle, types and tests, the unit tests (every crate's but phitex-live's; no TeX Live on the runner) |
| gate | `gate.yml` | every pull request to main, and by hand | the shards below, in the CI image, a job each |
| image | `ci-image.yml` | by hand, when the image changes | builds the CI image and pushes it to GHCR |
| research-shelf | `research-shelf.yml` | nightly, and by hand; not required | the research corpus built with `--shelf` from Shelf as served, against TeX Live's PDFs (below) |
| bench | `bench.yml` | after each release (started by `release.yml`), and by hand for any release; not required | the proof page's numbers (phitex.org/measured): the release's Linux binary against TeX Live's engines on the research templates, the manuals and the public edit matrix, in the CI image on hosted runners; `bench.json` attached to the release, which the site's deploy takes (`releases/latest/download/bench.json`) |
| release | `release.yml` | a tag `v1.6`, `v1.6.1`, `v1.61`, … on main | binaries, `SHA256SUMS`, the minisign signature, the GitHub release |

**The CI image:** `ghcr.io/accl-kaust/phitex-ci:<snapshot>`.
- It is `scripts/accl/phitex.def` as a Dockerfile (`ci/Dockerfile`): Arch
  Linux pinned to the Arch Linux Archive snapshot 2026/09/25, TeX Live
  2026.1 as those packages, and the repository's Rust toolchain. Nothing
  in it is downloaded at gate time.
- The oracles (TeX Live's own builds) come from the same pinned TeX Live,
  so a gate on GitHub compares with the same bytes as the clusters do.
- The manual corpus's documentation tree (`texlive-doc`, 3.1 GB) is in a
  second tag (`…-doc`) that only the corpus shards pull.

**The gate's jobs:** `gate.yml`, a job each (a matrix job a shard), the
commands of `scripts/accl/gate-shard.sh` without the cluster's staging
(`scripts/ci/gate-gh.sh`). This is what runs; nothing else decides a
merge.

| job | image | what |
|---|---|---|
| build | base | the CLIs (the users' release, and the profile/observe one the checks read) and phitex-tex's test binaries, passed to the others as the `store` artifact |
| build-cli | base | the users' release CLI alone, for the corpus, beside the build |
| build-tests | base | the tests shards' binaries, beside the build |
| shard: suites | base | phitex-tex's pdftex, edits, pages, page_steps, plain, etex, hints and inputs suites |
| shard: latex-0..3 | base | the latex target's tests, dealt out (its red corpus fixtures run and reported apart) |
| shard: ams | base | amsldoc `--exact-pdf` at -j1, -j8 and -j16, md5 against TeX Live's build in this image |
| shard: amsedit | base | amsldoc's edit histories at -j4, each edit's PDF against a cold build |
| tests: tests-0..2 | `-doc` | every other test binary: each crate's integration tests (the CLI's, on TeX Live, one at a time) and phitex-live's unit tests, dealt by their measured walls (`scripts/ci/shards.py`'s family `tests`); `scripts/accl/gate-known-reds.txt`'s reported apart |
| corpus: research-0..1 | `-doc` | the research corpus (below), byte-identical against TeX Live built in the job |
| corpus: manuals-0..15 | `-doc` | TeX Live's manuals (below), byte-identical against their oracles' pinned md5s |
| wasm | base | `scripts/wasm.sh check`: the engine as wasm32-wasip1-threads (its own build), its documents in Node at -j4 and -j1 against pdfTeX's |
| frontends | — | `frontends.yml`: the editors, the watch's viewer in Chrome (three jobs) and the browsers, on this tree |
| gate | — | green only when every job above is |

The corpus and tests shards start beside their build (build-cli,
build-tests), not after it: each pulls its image while the build runs,
then `scripts/ci/await-job.sh` waits for the build's job (red if it
failed) before its store is downloaded. `scripts/ci/free-disk.sh` removes
the runner's unused toolchains only when the root has less than 60 GB
free.

XeTeX is checked by the corpora (the research corpus's XeLaTeX
documents, the manuals' 75 XeLaTeX ones) and by phitex-tex's xetex tests
in the tests job; there is no XeTeX job of its own. Shelf is checked
nightly by `research-shelf.yml` (below), not by the gate: Shelf is
released on its own schedule, and the gate must not go red for a Shelf
release a pull request cannot change.

**TeX Live's manuals** (`ci/manuals.json`, `scripts/ci/manuals.py`): one
main document per TeX Live documentation package and the manuals it must
have (1,173: 1,098 pdfLaTeX, 75 XeLaTeX), each with its input tree's
hash, the engine and tools its oracle needed, and the md5 of the
oracle's PDF (TeX Live's engines to the fixpoint, built on mc from the
same image: `manuals.py oracle` then `pin`). The manuals shards build each
with the users' CLI at -j1 and -j4 (`scripts/ci/sweep.py`) against that
md5; one that differs gets its oracle built in the job for the first
differing object, and an oracle built there whose md5 is not the pinned
one is said (the image is not the one pinned from). Every manual is red
unless identical, but those in `ci/manuals-not-identical.tsv` (its id, a
tab, the cause, as the user decides; `ID -jJ` names its results at
-j J alone, a difference at another -j still red): they run and are
reported apart (`known-red.txt`), and one identical again is said. A manual in
`ci/manuals-slow.tsv` is identical at -j1 and -j4 given time but slower
than its limit (the sweep's 300 s, or its own `time_limit_s`, pdflatex's
wall on the gate's runner): a speed item, not a correctness one (the
user, 2026-11-04: an exact PDF is correct however long it takes). Its
row holds its measured times (PhiTeX at each -j, pdflatex, the node, the
job, the date). The gate keeps its limit for it, so the gate does not
grow by hours: a build of it that only runs past the limit is expected,
reported apart as `slow (listed)` in `known-red.txt`, never red, and
one within the limit at every -j is said there; a PDF of it that differs,
or an error, stays red. A manual in
`ci/manuals-pdftex-bugs.tsv` differs only where pdfTeX has a bug PhiTeX
does not copy (`docs/differences.md`). Its row lists that entry, a mask
and the oracle's objects the mask may change, and the manual passes as
`documented` only when everything else is identical: the objects'
places, every other object, and the listed objects once masked. On mc, every manual
at once: `CLUSTER=mc SWEEP_ARGS="--engines pdflatex,xelatex --tools
bibtex,biber,makeindex,glossaries" scripts/accl/corpus-sweep`.

**The research corpus** (`ci/research.json`, its files in `ci/research/`):
the templates researchers start from, across fields (IEEEtran, acmart,
llncs, elsarticle, revtex, aastex, mnras, amsart, achemso, apa7,
biblatex-chicago, thesis classes, beamer, …), each TeX Live's own file
copied unchanged with its source and licence in the list, and a few
written for it with the common packages (Times, Helvetica, Palatino,
TikZ, pgfplots, siunitx, algorithms, BibTeX, biber, makeindex,
XeLaTeX's fontspec, polyglossia and xeCJK). Each document is built by
TeX Live's engines to its fixpoint (`scripts/ci/manuals.py`'s oracle,
shell escape off, `SOURCE_DATE_EPOCH` fixed) and by the users' CLI
`--exact-pdf` at -j1 and -j4 (`scripts/ci/sweep.py`); a PDF that differs,
a build that fails or an oracle that fails is red, with the first
differing object (`scripts/ci/pdfdiff.py`). Two lanes, one list:
- **A, the gate** (`gate.yml`'s research shards): kpathsea over the
  image's TeX Live.
- **B, Shelf** (`research-shelf.yml`, nightly, not required): the same
  CLI with `--shelf`, a clean cache, from v1.shelf.phitex.org, against
  TeX Live's own engines building each document from a texmf tree of the
  same release's files alone, their formats made there by fmtutil
  (`shelf/scripts/tl-tree.sh`, shared with Shelf's release check
  `shelf/scripts/check.sh`), never the image's own tree. That tree is in
  TeX Live's place, `/usr/share/texmf-dist/`, where PhiTeX names Shelf's
  files (`phitex_shelf::TL`), the image's own TeX files removed from the
  lane's container (`tl_aside`; TeX Live's programs, its `scripts/`,
  stay): pdfTeX writes the path it found a file at (an
  included PDF's `/PTEX.FileName`), so the oracle is TeX Live for a user
  with that tree where TeX Live installs it. What Shelf's
  release lacks or PhiTeX reads otherwise from it shows here. A red is
  reported and fixed, never waived.
Shelf's release check can read the same list. On mc: `CLUSTER=mc
scripts/accl/gate-fast research`.

**Speed is not gated.** Hosted runners are shared and their timings are
noise. Thread counts above the runner's 4 cores still check exactness.
Speed bars are measured on mc and reported, never a merge condition.

**Safety:** documents are untrusted code. Every engine and tool run has
shell escape off, kpathsea's paranoid file access, CPU and wall-clock
limits and no home (`scripts/ci/common.py`). The workflows have no
secrets except release.yml's signing key, a read-only token except
ci-image.yml's package write, and no `pull_request_target`: a pull
request's code never runs with privileges.

## Merging to main

1. **A pull request dev → main** on GitHub. Nobody pushes to main directly.
2. **checks runs** by itself on the pull request.
3. **gate runs** by itself on the pull request; its last job, `gate`,
   is green only when every shard is.
4. **GitHub's branch protection on main** requires:
   - a pull request;
   - `checks` and `gate` green on its head commit;
   - the branch up to date with main;
   - no force push and no deletion;
   - all of this for admins too.
5. **Merging is a fast-forward** of main to the pull request's head, so the
   commit that passed is the commit on main. Then main goes to origin
   (Forgejo, its main protected the same way: no force push).

A red gate is fixed on dev, and the pull request picks up the new head;
there is no override.

## Releasing

1. **Tag `v<version>` on main**: `v1.0` (the first release), its updates
   `v1.6.1`, `v1.6.2`, …, then the milestones `v1.61`, `v1.618`, … (a
   digit a milestone: AGENTS.md). The tag's commit must
   carry a green `gate`. The release workflow checks this and stops
   otherwise.
   **The first stable tag** (v1.0) also flips the editor plugins' default
   download channel from nightly to stable, one line each in the
   frontends: `phitex-channel` in editors/emacs/phitex.el and `channel` in
   editors/nvim/phitex.lua's PhitexInstall. Until a stable release exists,
   GitHub's releases/latest is not found (it skips the nightly, a
   pre-release); the nightly is signed with its own key, ci/nightly.pub.
2. **`.github/workflows/release.yml`** builds the CLI for x86_64 and
   aarch64 Linux and for macOS (arm64, x86_64) and writes `SHA256SUMS`.
   Its last job runs in the GitHub environment `release`, which:
   - holds the secret key (`MINISIGN_SECRET_KEY`; the public key is
     `ci/minisign.pub`, key D15F554581F5B4BF, also in install.sh);
   - deploys only from `v*` tags;
   - waits for the user's approval of the run.
   It signs `SHA256SUMS`, adds GitHub's build provenance for each tarball
   (`gh attestation verify phitex-….tar.gz -R accl-kaust/PhiTeX`), and makes
   the GitHub release with the tarballs, `SHA256SUMS` and
   `SHA256SUMS.minisig`.
   **A dry run** is a push to the branch `release-dry` (`git push github
   dev:release-dry`): every step but the release, signed with a key made for
   the run.
   **The frontends' checks** (`.github/workflows/frontends.yml`) must pass
   before the release job (and a dry run's signing) runs: the x86_64 Linux
   binary just built, its viewer in it, with Emacs, Neovim 0.11 and VS
   Code's native engine (the frontends' `test/editors/run.sh`), the
   watch's own viewer in headless Chrome (`viewer/browser/watch.test.mjs`:
   what a person clicks in it, each test a reported bug), and the
   browser build of the same commit (the wasm core, the extension, the
   demo) in Chrome: the Overleaf extension on the mock Overleaf, the demo
   served locally, VS Code's built-in wasm engine. Each opens a project,
   waits for its first page, types words and finds them on the page, and
   fails on an exception or console error. VS Code's engine also follows
   the disk (`apps/vscode/test/disk.ts`): files saved over, made and
   removed outside the editor, a `.bib` among them, each build's pages a
   clean build's of the folder as it is then. The frontends' scripts are
   those of the PhiTeX-frontends commit `ci/frontends.commit` pins (moved
   on with them; a push to the branch `frontends-check` runs the checks
   alone). No job reaches overleaf.com or deploys anything. The gate runs
   the same checks (its job `frontends`, required by `gate`), so a pin
   moved on dev is tested before main takes it, not first at the tag.
   **By hand before the tag** (what CI does not cover): in a fresh Chrome
   profile with the extension built from the release's commit, a
   throwaway project on overleaf.com: the Instant view shows the first
   page; typed words reach the page; the main file is the one Overleaf
   names when another file is open; a figure replaced in Overleaf's file
   tree changes the page; an error's place opens the editor there. Also
   the VS Code UI (the panel, its buttons), which CI drives only through
   the extension's engine.
3. **`CHANGELOG.md`** gets the version's entry in the same pull request. The
   site (PhiTeX.org) regenerates `news.json` from it at its next deploy
   (docs/spec-distribution.md §4).
4. **Shelf** is released first, on its own schedule: by hand on GitHub
   (`.github/workflows/shelf.yml`: made in the CI image, checked against
   TeX Live's own engines, deployed to v1.shelf.phitex.org with the input
   `deploy`, then a pull request to dev naming it), or on mc
   (`shelf/scripts/accl-*.sbatch`). A PhiTeX release names the Shelf
   release it builds from (`shelf::RELEASE`), so Shelf is deployed before
   the PhiTeX that names it;
   research-shelf.yml checks that release as served.
5. **1.0** is the first release: the alpha's milestones moved to it
   (the user, 2026-10-31), every known issue fixed but the `.log`'s
   exactness, SyncTeX's places, speed, LuaLaTeX and interaction.

## Nightly

`.github/workflows/nightly.yml`, each night (and by hand): dev's newest
commit whose `checks` passed (and whose `gate`, if one ran, did not fail),
built as a release is, published as one pre-release tagged `nightly`,
replaced each time. Its version is the one it leads to, with the build's
time: the CLI's own while that is unreleased (1.0.0 before v1.0:
`1.0.0-nightly.YYYYMMDDHHMM`, before 1.0), else the next update's
(`1.0.1-nightly.…`, after 1.0, before 1.0.1). GitHub's "latest" never names a pre-release, so the stable
channel never sees it. `SHA256SUMS` is signed in the environment
`nightly` with a key of its own (`NIGHTLY_MINISIGN_KEY`; public
`ci/nightly.pub`), never the release key. `phitex upgrade` follows it
only with `update-channel = "nightly"` in the user's `phitex.toml`, or for
an install made by `PHITEX_CHANNEL=nightly` install.sh; it then takes the
nightly, or a stable release when one is later.

The nightly also runs the frontends' checks on its binary
(`frontends.yml`, as the release gate does) and the live demo
(`demo-live`: https://demo.phitex.org/ opened as a visitor, read only).
Both are reported: a red one does not hold the nightly back.
