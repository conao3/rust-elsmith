# package-lint data

`stdlib-changes` and `compat-symbols` are unmodified copies of the files in `data/` of [package-lint](https://github.com/purcell/package-lint) at commit `1865be780a16098f972fef50a52b21ca6ee04df9` (2026-09-03).

Copyright (C) 2014-2026  Steve Purcell, Fanael Linithien and contributors

The files are distributed under the GNU General Public License, version 3 or later (GPL-3.0-or-later), the license of package-lint and of Elsmith.

- `stdlib-changes` lists, for each Emacs release from 24.1, the functions, variables and features added and removed.
- `compat-symbols` is a cons cell `(VARIABLES . FUNCTIONS)` of the symbols that the `compat` package provides.

`build.rs` reads both files at build time and compiles them into the sorted lookup tables used by the `emacs-version-requirement` diagnostic. The executable never parses them at run time.
