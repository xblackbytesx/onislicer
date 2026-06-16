# Contributing to OniSlicer

Thanks for helping. This page covers the legal side of a contribution and the checks a change
must pass. How the code is put together, and the rules it follows, are in
[AGENTS.md](./AGENTS.md).

## License of contributions

OniSlicer is licensed under the GNU Affero General Public License, version 3 or (at your
option) any later version ([LICENSE](./LICENSE), with the additional terms in
[NOTICE](./NOTICE)). Everything you contribute is under that same license. You keep the
copyright in your work; there is no contributor license agreement.

## Sign off every commit (DCO)

Each commit must be signed off, certifying the
[Developer Certificate of Origin 1.1](./DCO): in short, that you wrote the change or otherwise
have the right to submit it under the project's license. Sign off with `-s`:

```sh
git commit -s -m "Your message"
```

That adds a line like this to the commit message:

```
Signed-off-by: Your Name <you@example.com>
```

Use the name and email you want on the record; the sign-off becomes part of the public history.
To sign off commits you already made on a branch: `git rebase --signoff master`.

## Code from elsewhere

Bring in code from another project only when its license is compatible with
AGPL-3.0-or-later (for example MIT, BSD, Apache-2.0, GPL-3.0-or-later, AGPL-3.0). Keep its
copyright and license notices, and name the source in the commit message. When in doubt, ask
in the pull request first.

## Checks

Before opening a pull request:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

New source files start with:

```rust
// SPDX-License-Identifier: AGPL-3.0-or-later
```

## Name and logo

Forks and derived products need their own name and logo; see [TRADEMARKS.md](./TRADEMARKS.md).
