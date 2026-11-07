# 0032. Inter and JetBrains Mono under the SIL Open Font License

- **Status:** Accepted; amends [0009](0009-dependency-license-policy-and-private-first-repo.md)
- **Date:** 2026-11-07

## Context

The UI's design uses two typefaces: Inter for text and JetBrains Mono for data
(tokens, durations, ids, payloads). Until now it fell back to the system stacks
([docs/ui.md](../ui.md) section 2.4), because both fonts are licensed under the SIL
Open Font License 1.1 (`OFL-1.1`), which is not on the allowlist of
[ADR 0009](0009-dependency-license-policy-and-private-first-repo.md). System stacks
look different on every machine, and the monospaced one in particular varies in width
and in how it draws zero and the letter O.

The OFL is a permissive font license without effect on the software that uses the
font: fonts may be used, bundled and redistributed with any software, including
commercial software, provided that every copy carries the copyright notice and the
license, that the fonts are not sold on their own, and that a modified version does
not use a Reserved Font Name. Neither font declares a Reserved Font Name.

The user approved an exception for exactly these two fonts on 2026-11-07.

## Decision

- **Exception:** the npm packages `@fontsource/inter` and `@fontsource/jetbrains-mono`
  are allowed under `OFL-1.1`, in the UI's dependencies (`ui/`) only. The exception
  names the two packages; any other package under the OFL, a font or not, and these
  packages in another project, still need their own decision.
- **Self-hosted files:** the fonts ship as WOFF2 files in the UI bundle, served by
  orrery from its own origin like every other asset. No request goes to a font CDN or
  any other origin, and the content security policy (`font-src 'self'`) is unchanged.
  Only the weights the design uses are bundled: Inter 400, 500 and 600, and JetBrains
  Mono 400, each in the Latin and Latin Extended subsets. The system stacks stay as the
  fallback behind them.
- **Attribution duty:** every copy of the UI bundle carries the full OFL text with the
  copyright line of each font, taken unchanged from the package, and a NOTICE naming
  the two fonts, their authors, their source and the license. They are served beside
  the fonts at `/fonts/`. The fonts are never sold on their own, and no modified
  version is made; a subset taken from the packages keeps the fonts' names, which the
  OFL allows when no Reserved Font Name is declared.
- **Enforcement:** `python/tools/check_licenses.py` holds the two packages as
  exceptions of the `ui` project only, so any other package under the OFL fails
  `just lint`. The packages, the exception and its test land together; the font files
  and notices land in the commit where the UI first uses the fonts.

## Consequences

- The UI looks the same on every machine, and data in mono is aligned and legible.
- The bundle grows by up to eight font files of 7 to 37 KB each. A browser fetches a
  subset only when the page uses a character in its range, so an English page loads
  four of them, about 93 KB, once: they are hashed and cached for a year.
- An upgrade of either package must keep the shipped license text identical to the
  package's, and a test of the UI must compare them, so the duty cannot drift.
- The policy's allowlist is unchanged: this is a named exception, like those of
  [ADR 0011](0011-license-exceptions-and-automated-license-checks.md).

## Alternatives considered

- **Keep the system stacks.** Rejected by the user's decision: the design's type
  differs from machine to machine.
- **Load the fonts from Google Fonts or another CDN.** Rejected: it sends every
  viewer's address to a third party, fails offline and in air-gapped installs, and
  needs a wider content security policy.
- **Allow the OFL in general.** Rejected: the approval covers two fonts, not a license.
- **Commit the font files without a package.** Rejected: the package pins the files
  by lockfile integrity, carries the license the check reads, and makes an upgrade a
  version change instead of copied binaries.
- **The variable versions of the fonts.** Rejected: one file per subset holds every
  weight from 100 to 900, more than the design needs.
