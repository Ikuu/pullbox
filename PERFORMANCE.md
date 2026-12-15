# Pullbox performance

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
