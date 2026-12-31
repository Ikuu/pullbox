# Pullbox performance

## AVIF encoding presets

**Balanced** is the default. It uses avifenc speed 8. **Compact** uses
avifenc's default speed (6 on the test machine). **Fast** uses speed 10
for lossy JPEGs and 8 for other inputs and lossless mode. All presets
keep the chosen quality setting and the original page if the AVIF is
at least as large. The same quality setting can give different decoded
results at different speeds.

### Generated pages

These measurements compare 0.15.0 (`94f64f7`) with the new Balanced default
on an i5-13600K (20 logical CPUs, 32 GiB RAM) running Linux, Rust 1.100.1
and avifenc 1.4.2 with libaom 3.15.3. Each time is the median of three
complete conversions of a fresh CBZ copy. The timer includes copying,
extraction, encoding, repacking, syncing and replacing the archive.
Temporary originals are deleted locally to keep them out of the desktop
trash. Each generated page is distinct and measures 1200 × 1800 pixels.

| Conversion | 0.15.0 | Balanced | Speedup | Output CBZ, before → after |
| --- | ---: | ---: | ---: | ---: |
| 16 JPEGs, quality 80 | 11.407 s | 1.895 s | 6.0× | 12.04 → 16.92 MB |
| 8 greyscale PNGs, lossless | 1.661 s | 0.517 s | 3.2× | 16.59 → 16.70 MB |

The JPEG input was 54.06 MB. Both settings saved space, but the faster
encode retained less detail on this fixture. RGB peak signal-to-noise
ratio fell from 32.34 to 30.36 dB (higher is better). For comparison,
an earlier run with the Fast setting took 0.782 s and produced a 26.24 MB
archive at 28.61 dB. The PNG input was 39.40 MB and both lossless outputs
matched the original pixels exactly.

| Workload | Average logical CPUs, before → after | Peak encoder RSS, before → after |
| --- | ---: | ---: |
| JPEG | 3.60 → 6.95 | 296 → 572 MiB |
| PNG | 3.22 → 6.56 | 176 → 356 MiB |

CPU usage includes the benchmark and its encoder children across the three
timed runs. Peak encoder count rose from four to eight. The Linux sampler
checks combined encoder RSS every 5 ms, excludes Pullbox itself, counts
shared pages once per encoder and can miss short peaks.

After timing, the harness checks all page names and dimensions, decodes
every AVIF in the final archive and compares it with the decoded source.
The lossless fixture stores grey pixels as RGB so it also exercises
greyscale detection. The lossy fixture has sharp edges, gradients and
grain. Results will vary with the artwork and the encoder.

### Resource limits

The shared pool allows up to half the available logical CPUs, rounded
down, with a minimum of one and a maximum of eight single-threaded
encoders. The pool also respects a smaller Rayon thread count. Each comic
gets a memory budget of 25% of Linux MemAvailable, capped at 1 GiB
(512 MiB fallback). Each worker reserves an estimated 32 MiB plus 20
bytes per pixel for lossy JPEGs or 32 bytes per pixel for other pages.
A page with unknown dimensions or an estimate above the budget runs
alone. Actual usage can exceed the estimate.

### Reproduce the default settings comparison

With the prerequisites below, run

```sh
CARGO_BUILD_JOBS=5 nice -n 8 python3 tools/measure.py --avif 94f64f7 WORKTREE
```

With `--avif` and no revisions, the script compares HEAD with the working tree.

The older eight-page benchmark uses one 300 × 400 JPEG and seven identical
600 × 900 JPEGs. Run it with `python3 tools/measure.py 94f64f7 WORKTREE`.

## Earlier measurements

These local measurements compare 0.8.0 (`8746d9e`) with `f3e519f`. Both
workloads used the same generated comics on Linux, an Intel i5-13600K,
Rust 1.100.1 and avifenc 1.4.2. Times are in milliseconds. Each cell shows
the median and the slowest sample in parentheses, except for the first scan
which ran once per revision.

## Library operations

| Workload | Runs | 0.8.0 | Updated |
| --- | ---: | ---: | ---: |
| First scan, 500 CBZs | 1 | 3.308 | 2.446 |
| Unchanged scan, 500 CBZs | 7 | 1.689 (2.066) | 1.090 (1.251) |
| Edit titles in 20 CBZs | 5 | 2.088 (2.369) | 1.905 (2.183) |
| Submit 100 settings saves | 7 | 0.412 (0.444) | 0.005 (0.009) |
| Six searches, 10k records | 11 | 7.275 (7.290) | 0.365 (1.248) |
| Six searches, 50k records | 11 | 37.389 (37.693) | 2.096 (7.422) |
| Sort 10k records | 7 | 70.639 (71.356) | 11.075 (11.176) |
| Sort 50k records | 7 | 416.446 (419.481) | 69.213 (76.157) |
| Refresh after one edit, 10k + 500 records | 7 | 77.690 (78.675) | 12.678 (13.048) |
| Refresh after one edit, 50k + 500 records | 7 | 451.355 (453.134) | 79.323 (80.674) |

Search scans every record for six prefixes of “writer”. The first sample
includes building the cached text. The interactive search box can also narrow
the previous result list. Search timings exclude rendering and sorting.
The sort fixture uses the same series and shuffled issue filenames, so ties
exercise natural filename comparison heavily. Refresh measures loading a
single comic and updating derived views, with no archive write.

Settings timings measure caller time. The updated writer can combine pending
requests and completes work in the background. The final flush is tested
separately. The scans use small single-page copies on warm local storage.
The first scan starts with an empty database. It does not flush OS caches.

## Archive operations

| Workload | Runs | 0.8.0 | Updated |
| --- | ---: | ---: | ---: |
| Cached thumbnail | 11 | 0.296 (0.346) | 0.293 (0.352) |
| Uncached thumbnail | 11 | 3.637 (4.336) | 3.630 (3.659) |
| Reverse eight pages | 7 | 0.278 (0.372) | 0.330 (0.485) |
| Compress eight pages to AVIF | 3 | 139.566 (139.598) | 150.758 (154.245) |

Rewriting took an extra 0.052 ms in this run. The updated code checks the
page count, syncs the replacement and retains a backup until installation
succeeds. The fixture uses local disposal of temporary originals to avoid
putting test files in the desktop trash.

AVIF compression took about 8% longer with the four-encoder limit. Sampled
peak combined encoder RSS fell from 252,028 to 145,176 KiB, about 42%.
Both outputs retained eight pages and went from 768,767 to 105,808 bytes.
The Linux sampler checks encoder processes every 5 ms. It can miss short
peaks, counts shared memory once per process and excludes Pullbox itself.
These numbers depend on image dimensions, encoder version and CPU count.

## Reproduce

Use Python 3.12 or newer, Git, the Rust build dependencies and avifenc.
Run `cargo test --locked` once to populate the dependency cache. From the
repository root run

```sh
python3 tools/measure.py 8746d9e f3e519f
```

With no arguments the script compares 0.8.0 to committed HEAD. It extracts
each revision to a temporary directory and adds a Rust test harness there.
Cargo runs offline with the application optimised at level 2, sharing the
repository's target directory. The benchmark uses disposable library,
configuration and cache directories. It leaves the checkout unchanged.
