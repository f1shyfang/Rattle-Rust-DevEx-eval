# Rattle / Rust CLI reimplementations

Five command-line tools, each implemented twice, with a Rattle implementation under `<app>/` and a Rust implementation under `rust/<app>/`.

| Tool | Rattle | Rust |
| --- | --- | --- |
| `sd` | `sd/` | `rust/sd/` |
| `fend` | `fend/` | `rust/fend/` |
| `jql` | `jql/` | `rust/jql/` |
| `qsv` | `qsv/` | `rust/qsv/` |
| `ouch` | `ouch/` | `rust/ouch/` |

## Pins

- Rattle source snapshot `f9999401de964bea48518bd28ab5c2d31ae07cb1`
- Rattle toolchain checkout `3237c1496bb7566637d2bacf51c67d8c984d4e56`, x86_64 Linux
- Rust sources are `sd` `502f49cbbb07d1f35b5dac0f97fdcf9c0f4442e7`, `fend` `9cc5daf437d05eecc55ea75b5cca74529fa523d8`, `jql` `3796d0cee8dc68c4581cfc616cf3d8f9df46f0f9`, `qsv` `15169337a58c15cbc6c23af10a1fd1857a205235`, `ouch` `02a35059f8294bacf3a13f80eefec2ed2ccb21a3`

## Prerequisites

Your pinned Rattle checkout must contain its compiler at `build/rattle` inside the module. Prepare it by following the upstream Rattle README, which uses `bootstrap.sh` at the module root for a local bootstrap.

## Rattle module override

Each `<app>/MODULE.bazel` declares `bazel_dep(name = "rattle")` with a relative `local_path_override` of `../../rattle/rattle`, which points at a Rattle checkout beside this repository.

```bash
export RATTLE_MODULE="$PWD/../rattle/rattle"   # absolute path to your Rattle checkout
```

`$RATTLE_MODULE` is a placeholder, so set it to wherever the checkout lives. The loops below pass it as `--override_module=rattle="$RATTLE_MODULE"`, and Bazel uses that absolute path for the dependency.

## Build and test with Bazel

Bazel 9.3.1, with targets `//:<app>` and `//:<app>_test`. Each app directory is its own Bazel root, so the loop enters one directory per app and stops at the first failure.

```bash
export RATTLE_MODULE="$PWD/../rattle/rattle"
FLAGS=(--lockfile_mode=off --override_module=rattle="$RATTLE_MODULE")
# Optional, once the repository cache is populated:
# FLAGS+=(--repository_disable_download)

for app in sd fend jql qsv ouch; do
  ( cd "$app" &&
    bazel build "${FLAGS[@]}" //:"$app" &&
    bazel test  "${FLAGS[@]}" //:"$app"_test
  ) || exit 1
done
```

`--lockfile_mode=off` stops the build reading or updating a module lockfile, and `--override_module=rattle="$RATTLE_MODULE"` points the Rattle dependency at your checkout. The commented `FLAGS` line adds `--repository_disable_download`, which makes a repository cache miss an error. That flag covers downloads. Module resolution during analysis can still reach the registries it needs, so populate the repository cache first.

## Build and test with Cargo

Toolchain `+nightly-2026-08-15`, one app at a time.

```bash
for app in sd fend jql qsv ouch; do
  cargo +nightly-2026-08-15 build --locked --offline --manifest-path "rust/$app/Cargo.toml" &&
  cargo +nightly-2026-08-15 test  --locked --offline --manifest-path "rust/$app/Cargo.toml" ||
  exit 1
done
```

`--locked` refuses to touch `Cargo.lock` and `--offline` resolves nothing over the network. Every locked dependency therefore has to sit in the local Cargo cache already, so populate that cache once with network access and then run the offline commands.

## Smoke check

A minimal `sd` stdin round trip, run from the repository root against the build artifact. Point `SD` at the build you made. The Rattle build leaves it at `sd/bazel-bin/sd`, and the Rust build leaves it at `rust/sd/target/debug/sd` when `CARGO_TARGET_DIR` is unset.

```bash
SD=sd/bazel-bin/sd            # Rattle build
# SD=rust/sd/target/debug/sd  # Rust build when CARGO_TARGET_DIR is unset

printf 'hello world\n' | "$SD" 'hello' 'goodbye'
# goodbye world
```

An ordinary `ouch` archive round trip, tested the same way on both builds. Run it from a fresh scratch directory, with `OUT` pointing at the chosen `ouch` binary by absolute path. The fresh scratch directory keeps the fixed test files out of the caller's workspace.

```bash
printf 'archive round trip\n' > note.txt
"$OUT" compress note.txt note.tar.gz -q
"$OUT" decompress note.tar.gz --dir result -q
cmp note.txt result/note.txt
```

## Test scope for ouch

- In Rattle, `ouch/src/tests.rt` keeps two synthetic raw DEFLATE round trips, one text payload and one binary payload. The broader native suites are omitted from this publication.
- In Rust, the native `rust/ouch` suite includes the CLI and codec integration tests plus the gzip and safe archive basename unit tests.

## Notices and licensing

`notices/sd-MIT.txt`, `notices/fend-MIT.txt`, `notices/jql-MIT.txt` and `notices/jql-APACHE.txt` carry upstream notices for reproduced CLI compatibility text.

| Source | Pin |
| --- | --- |
| [chmln/sd](https://github.com/chmln/sd/tree/4a7b216552d64134c0fa17a59b9d557d89019f0f) | `4a7b216552d64134c0fa17a59b9d557d89019f0f` |
| [printfn/fend](https://github.com/printfn/fend/tree/71f3fcd796ca87074a94452162ca0a7044ca5da3) | `71f3fcd796ca87074a94452162ca0a7044ca5da3` |
| [yamafaktory/jql](https://github.com/yamafaktory/jql/tree/3caa45eda5284864d4639317ccea3273874f03c2) | `3caa45eda5284864d4639317ccea3273874f03c2` |

These are source references for the notices, not runtime inputs.

## Publication notes

Publication-only changes are this developer guide, the portable description of the Rattle module override, the filtered ouch native test coverage, and the omitted broad differential harnesses and historical evidence.

One historical-examples integration test file in `rust/fend` is omitted from this publication.

The separate Rattle toolchain (compiler, std, and zlib examples) and the Cargo dependencies are referenced by build only, with their notices upstream.

Exploratory jql/qsv candidate notes live in [`jql-qsv/`](jql-qsv/).
