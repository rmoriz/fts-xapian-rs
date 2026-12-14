# Benchmark: fts-xapian-rs vs. fts-xapian

Erzeugt von `bench/run.sh` (Docker, Debian trixie, Dovecot 2.4.1, Xapian).
Suchlatenz misst `doveadm search` inkl. Prozessstart; p50/p95/p99 über 10 Queries × 5 Wiederholungen.


| Metrik | fts-xapian 1.9.3 | fts-xapian-rs |
|---|---|---|
| Bulk-Index (10000 Mails, 5 Mailboxen) | 23804 ms | 2544 ms |
| Suche p50 (doveadm search) | 55296 µs | 21705 µs |
| Suche p95 | 90908 µs | 65633 µs |
| Suche p99 | 94659 µs | 83024 µs |
| Peak RSS (alle Dovecot-Prozesse) | 29 MB | 29 MB |
| Indexgröße | 9 MB | 10 MB |
| Zustellung (200 Mails, doveadm save) | 7740 ms | 10939 ms |

| Query (Median, µs) | fts-xapian 1.9.3 | fts-xapian-rs |
|---|---|---|
| `body rechnung` | 58328 | 19285 |
| `body angebot` | 63058 | 17381 |
| `body invoice` | 54901 | 16305 |
| `subject angebot` | 38228 | 15535 |
| `body "rechnung angebot"` | 66358 | 65633 |
| `text rechnung` | 90908 | 25649 |
| `header X-Spam-Flag YES` | 30270 | 30012 |
| `body factura` | 56218 | 23671 |
| `body "contrat client"` | 49109 | 27704 |
| `body zzznotpresentword` | 33134 | 19930 |

Hinweise: Die Suchlatenz enthält den Start des `doveadm`-Prozesses (gleicher Anteil für beide Backends).
Peak RSS ist die maximale Summe der RSS aller Dovecot-Prozesse (50-ms-Sampling). Zustellung misst
`doveadm save` (kein LMTP-Sink). Beide laufen mit Default-Konfiguration (index_unknown_headers=no):
Suchen auf unbekannte Header ohne index_unknown_headers und Mehr-Token-Suchen kosten die
Kandidatenprüfung bzw. den exakten Scan. SEARCH TEXT wird über das kombinierte Header-/Body-Feld
beantwortet.

Reproduzieren: `BENCH_COUNT=10000 ./bench/run.sh`
