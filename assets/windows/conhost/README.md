# Console Host

`conpty.dll` and `OpenConsole.exe` are the pseudo-console host that OnlyTerm
loads from beside its executable instead of the one in Windows. The two files
are **one pair of one version**: update, check and roll them back together.
Background: [the plan](../../../docs/plans/2026-12-17-conpty-paste-dev-api.md) and
[why the pair was updated](../../../docs/investigations/2026-12-17-codex-paste-conpty.md).

## What is here

[`manifest.json`](manifest.json) is the single record of the pair: package,
version, source, package hash, per-file SHA-256 and size, signer. The test
`crates/support/onlyterm-input-probe/tests/conpty_paste.rs` fails when a file
differs from the manifest, and also drives a real ConPTY with these two files.

| File | Version | Source |
|---|---|---|
| `conpty.dll` | 1.25.2611.09001 | `runtimes/win-x64/native/conpty.dll` |
| `OpenConsole.exe` | 1.25.2611.09001 | `build/native/runtimes/x64/OpenConsole.exe` |

Package: [Microsoft.Windows.Console.ConPTY 1.25.261109001](https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY/1.25.261109001),
x64, MIT, built and signed by Microsoft (the files carry a valid Authenticode
signature of `Microsoft Corporation`, issued by `Microsoft Code Signing PCA 2024`).
Windows 10 1809 (10.0.17763) or newer.

The pair is copied into the build output by `crates/apps/onlyterm-gui/build.rs`
(by content, so a new pair replaces an old copy), and from there into
`ci/dev-install.ps1`, `ci/deploy.sh` and `ci/windows-installer.iss`.

## Why the pair matters

The pair decides how typed and pasted text becomes console input. Version
1.22.250204002 (the previous pair) turned every character of a bracketed paste
into a serialized key report when an application asked for Win32 input mode
together with `ENABLE_VIRTUAL_TERMINAL_INPUT`, as Codex CLI 0.178 does. Codex
then kept only the line ends of a pasted text. The stand in
`crates/support/onlyterm-input-probe` reproduces this on 1.22 and shows the
text kept on 1.25.

## How to update

1. Pick the version from the NuGet index of `Microsoft.Windows.Console.ConPTY`
   (a stable one; no preview). Download the `.nupkg` into a new, empty folder.
2. Compare its SHA-512 with the `packageHash` of the version's NuGet catalog
   entry. Check that both files are x64, that their Authenticode signatures are
   valid and chain to `Microsoft Root Certificate Authority 2011`, and that both
   carry the same version.
3. Run the stand on the **old** pair and on the **new** one, the same
   executable in two folders: `ci/input/compare-pairs.ps1 -OldPair <folder>
   -NewPair <folder>` (after `cargo build -p onlyterm-input-probe`). Keep the
   result. Do not replace the files if the new pair does not keep the text.
4. Replace both files, rewrite `manifest.json` and this table, add a changelog
   entry, and run the stand test again.

Rolling back means putting back both files and the manifest of the previous
commit; the old paste defect returns with them.
