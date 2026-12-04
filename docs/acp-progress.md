# Progres integrasi ACP (Devin)

Laporan per fase untuk `docs/acp-plan.md`. Kontrak hasil Fase 0: `docs/acp-contract.md`.

## Fase 0 — 4 Des 2026

- **Status:** selesai (dengan dua celah rekaman yang dicatat di bawah).
- **Yang dikerjakan (commit):**
  - `0e0d185c` docs(acp): Fase 0 contract from recorded OpenCode 2.3.2 and Devin ACP traffic
    (juga memasukkan `docs/acp-plan.md` dan `docs/acp-agent-prompt.md` yang sebelumnya belum di-track)
  - commit laporan ini (docs(acp): Fase 0 progress report)
- **File baru / diubah:** `docs/acp-contract.md` (baru), `docs/acp-progress.md` (baru), `docs/acp-plan.md` dan
  `docs/acp-agent-prompt.md` (baru di-track, isi tidak diubah). Tidak ada kode produk yang diubah.
  Skrip spike (proxy pencatat, klien Drive, skrip ACP, analisis) ada di `$TMPDIR/acp-work/`, tidak di-commit.

### Verifikasi

- `scripts/guardrails.sh` → `guardrails: ok (11/11 passed in 62.9s)`. `scripts/clippy.sh` tidak dijalankan (fase ini tidak menyentuh Rust).
- **Rekaman app ↔ OpenCode:** `opencode serve` 2.3.2 di belakang proxy pencatat Bun; app (`target/dev-fast/opencode-desktop`)
  dijalankan dalam mode Drive (`OPENCODE_DRIVE`) dengan `--server <proxy>` dan dikendalikan skrip lewat WebSocket
  (`ui.snapshot`/`ui.focus`/`ui.type`/`ui.enter`/`ui.captureImage`). 207 request dan 2 stream SSE terekam. Skenario dan hasilnya:

  | Skenario | Hasil |
  |---|---|
  | Boot + buka proyek (Drive menambah proyek `--directory` lewat `projects::home::add`) | OK, urutan boot terekam |
  | Session baru + prompt baca/edit/tulis | OK: 1 read, 1 edit, 1 write; 2 izin edit di dock (keduanya *Allow once*); file berubah |
  | Prompt shell dengan izin → *Deny* | OK: tool gagal, turn "Interrupted" |
  | Susulan saat sibuk | OK: dikirim `delivery:"steer"`, tampil "Pending", terkirim setelah langkah berjalan, dijawab ("Four") |
  | Stop sebelum ada output | OK: `interrupt` + `wait` + `revert/stage` + `revert/commit`, prompt kembali ke composer |
  | Stop di tengah stream | OK: teks terpotong, label "Interrupted" |
  | Home → buka session dari daftar | OK |
  | Restart app → buka session lama | OK, urutan baca halaman (`limit=12` lalu `limit=68&cursor=`) terekam |
  | Izin tertunda + antrean `queue` (via `curl` ke proxy) | OK: bentuk `GET …/permission` dan `GET …/inbox` terekam |
  | `/api/fs/list` (via `curl`) | OK: bentuk terekam |

- **Rekaman Devin (`devin acp` 3000.16.11):** initialize, session/new, prompt baca + edit (2) + tulis, izin shell *allow_once*,
  izin *reject_once*, update `plan`, `session/cancel` di tengah stream, cancel saat izin tertunda, `session/list` (dengan dan tanpa
  `cwd`), `session/load` × 4 (412–508 ms). Semua turn berakhir dengan `stopReason` yang diharapkan.
- **Proses tersisa:** setelah semua uji `pgrep -fl "devin acp"` kosong; proxy, `opencode serve` uji dan app Drive dimatikan.

### Penyimpangan dari plan

Dirinci di `docs/acp-contract.md` bagian 1 (K1–K17). Yang paling berpengaruh:
- **K1** tidak ada `session.prompted` di server 2.3.2; urutannya `session.inbox.enqueued` → `execution.started` → `inbox.delivered`.
- **K4** nama tool v2 `shell` dan kunci `path` (bukan `bash`/`filePath`).
- **K5** halaman pesan memuat pesan `idle` per eksekusi; server membuat satu pesan asisten per langkah LLM.
- **K7** Stop sebelum output memakai `revert/stage`+`revert/commit` dan `experimental/session/:id/wait` → wajib-minimal.
- **K8/K14** diff Devin berisi isi file penuh; replay `session/load` kehilangan diff dan input edit → jembatan perlu store sendiri di disk.
- **K11/K12** mode bawaan Devin tidak meminta izin untuk edit (hanya shell); penolakan tidak menghentikan turn Devin.
- **K13** slug session Devin tanpa awalan `ses_`, padahal beberapa fitur app mengandalkannya → ID `ses_` sintetis untuk semua session.

### Masalah terbuka / risiko baru

- **Celah rekaman 1 — pemilih folder:** dengan `--server`, "Add project" memakai dialog folder native (tidak tampil di mode Drive),
  jadi `GET /api/fs/list` lewat UI pemilih server plugin belum terekam dari app; bentuknya diambil dari `curl` + kode
  `features/projects/src/remote_picker/mod.rs`. Diverifikasi di Fase 3 saat jembatan jadi server plugin.
- **Celah rekaman 2 — endpoint yang tidak muncul:** `…/view`, `…/agent`, `…/model`, `…/message/:id`, PATCH/DELETE session dan inbox
  tidak dipanggil di skenario ini; mengikuti plan §5.
- **Prefetch boot** (`K15`) bisa memicu beberapa `session/load` sekaligus; perlu antrean load di jembatan.
- **Lama `session/load` untuk session besar** belum diukur (sengaja tidak memuat session nyata milik pengguna). Session kecil ±0,5 s.
- **Kunci session Devin:** `session/list` memuat `_meta["cognition.ai/isLocked"]`/`lockHolderPid`; perilaku saat session yang sama
  dibuka dua proses `devin acp` belum diuji.
- **`initialize` ±2,1 s** karena Devin menyambung ke server MCP global pengguna dulu; masuk anggaran cek `/api/info` plugin.
- **Auth** (`devin auth logout` → login lewat app) belum diuji (dijadwalkan Fase 3; tidak ingin memutus login pengguna di Fase 0).
- Respons `/api/config` server asli memuat konfigurasi MCP pengguna termasuk header kredensial; jembatan tidak boleh meneruskan
  konfigurasi apa pun (cukup `[]`). Rekaman mentah di `$TMPDIR` berisi data ini dan sebaiknya dihapus setelah review.

### Pertanyaan untuk reviewer

Keputusan R1–R7 di `docs/acp-contract.md` bagian 11 (ringkas):
1. R1: ID `ses_` sintetis untuk session lama Devin? (rekomendasi: ya)
2. R2: satu pesan asisten per turn untuk Fase 1–2? (rekomendasi: ya)
3. R3: jembatan menyimpan transkrip sendiri di disk agar diff bertahan saat dibuka ulang? (rekomendasi: ya)
4. R4: `revert/commit` cukup menyembunyikan pesan dari store (riwayat Devin tidak ikut mundur)?
5. R5: steer diperlakukan sebagai queue (terkirim setelah `end_turn`)?
6. R6: biarkan mode Devin `accept-edits` (edit tanpa dock)?
7. R7: 404 untuk `client-mcp`, `experimental/flag`, `rpc/experimental.browser/*`; bentuk kosong untuk stub lain?

### Saran untuk Fase 1

- Pakai mode Drive + proxy pencatat yang sama untuk verifikasi: arahkan `--server` ke jembatan, jalankan skrip skenario, bandingkan
  urutan request dengan bagian 3.1 kontrak dan tangkap layar timeline.
- Mulai dari store + generator ID (`ids.rs` port) + halaman pesan dengan pesan `idle`, karena hampir semua tampilan bergantung pada
  `GET …/message` yang dipicu `session.step.started`.
- Tangani `id` JSON-RPC sebagai `serde_json::Value` (Devin memakai UUID string) dan buang stderr Devin selain ekor 8 baris.

## Fase 1 — 4 Des 2026

- **Status:** selesai (chat teks). Beberapa jalur yang diimplementasikan belum diuji manual; dicatat di "Masalah terbuka".
- **Yang dikerjakan (commit):**
  - `4ec8ec4f` docs(acp): contract with Fase 0 review decisions R1-R8 and corrections (langkah 1)
  - `ba2cc5f8` feat(acp): acp-bridge crate serving OpenCode's API over devin acp (Fase 1: text chat)
  - `0e4f281d` feat(acp): --acp-bridge entry in run_native (native only)
  - commit laporan ini (docs(acp): Fase 1 progress report, R7 decided)
- **File baru:** `crates/acp-bridge/{Cargo.toml, src/{lib,agent,bridge,http,ids,load,payload,routes,rpc,session,sse,store,turn}.rs}`
  (2 897 baris, file terbesar 457), `apps/desktop/src/workspace/lifecycle/launch/acp_bridge.rs`.
- **File diubah:** `Cargo.toml` (member), `Cargo.lock`, `apps/desktop/Cargo.toml` (dep non-wasm),
  `apps/desktop/src/lib.rs` (+2 baris setelah `askpass::run_if_asked()`), `apps/desktop/src/workspace/lifecycle/launch/mod.rs`
  (`pub mod acp_bridge` non-wasm), `ARCHITECTURE.md` (baris tabel crate), `docs/acp-contract.md` (R1–R8, koreksi review, R7).

### Cara menjalankan

```sh
OPENCODE_ACP_PASSWORD=<pw> target/dev-fast/opencode-desktop --acp-bridge [-- devin acp]
# stdout baris pertama: {"port":N}; tanpa env, password dibaca dari baris pertama stdin.
# lalu app: --server http://127.0.0.1:N dengan OPENCODE_SERVER_PASSWORD=<pw> (atau Settings › Servers).
```
Data jembatan: `<data app>/acp-bridge/devin/` (`sessions.json` + `<ses_id>.jsonl`), folder 0700, file 0600.

### Desain singkat

- Satu event loop (`bridge.rs`) memiliki semua state; thread HTTP per koneksi, pembaca stdout/stderr agent, dan ticker 500 ms
  hanya mengirim `Event`. Balasan yang harus menunggu (`create`, halaman pesan saat load, daftar session, `wait`) disimpan sebagai
  `Wait` dengan tenggat dan dijawab setelah setiap event.
- State machine eksplisit (`enum` + `step`): proses agent (`agent.rs`: Spawning → Initializing → Ready / AuthRequired / Exited),
  korelasi JSON-RPC (`rpc.rs`: Pending → Answered / AgentGone / TimedOut, id agent sebagai `Value`), turn + blok streaming
  (`session.rs`: Idle → Prompting → Streaming → Cancelling → Idle; blok None / Open{kind, ordinal}), pelanggan SSE (`sse.rs`:
  Connecting → Open → Closed, backlog 8192 → konsumen lambat diputus), link session B1 (`session.rs` `Link`: Creating / Unloaded /
  Loading{replay} / Active / Failed), daftar session (`ListState`: NotFetched / Fetching / Fetched / Refreshing).
- HTTP: bind 127.0.0.1:0, Basic auth di semua rute (perbandingan waktu-konstan), `Host` hanya `127.0.0.1:<port>`/`localhost:<port>`
  (selain itu 403), tanpa CORS, keep-alive 30 s, SSE chunked dengan `: heartbeat` segera lalu tiap 15 s.
- ID: port algoritma `ids.rs` (ascending/descending); `ses_` deterministik untuk session daftar (waktu `createdAt`, counter dan
  sufiks dari FNV-1a `sessionId`); pesan `idle` dan event `session.execution.*` penutupnya berbagi sufiks.
- Store: transkrip JSONL per session milik jembatan (`{"msg"}` upsert, `{"drop"}` untuk rewind), peta atomik (tmp + rename).

### Verifikasi

- `cargo clippy -p acp-bridge --all-targets -- -D warnings`: bersih.
- `scripts/guardrails.sh`: `guardrails: ok (11/11 passed)`.
- `scripts/clippy.sh`: **gagal, tetapi bukan karena perubahan ini** — 408 error di crate lain (`browser-policy`, `browser-pane`,
  `apps/desktop/src/surfaces/browser/…`, `session/pages/machines.rs`, …), tidak satu pun di `crates/acp-bridge`,
  `launch/acp_bridge.rs`, `launch/mod.rs` atau `lib.rs`. Dicek: `cargo clippy -p browser-policy` dengan perubahan di-stash juga
  gagal (4 error). Kemungkinan lint baru di toolchain 1.99.1; perlu diputuskan terpisah dari fase ini.
- `cargo check -p opencode-web --lib --target wasm32-unknown-unknown`: lolos; `acp-bridge` tidak ada di pohon dependensi wasm
  (`pwsh` tidak terpasang, jadi `scripts/web.ps1 -Check` tidak bisa dijalankan; `web-clock.ts` tidak dijalankan).
- **Skenario (mode Drive, `--server` → proxy pencatat → jembatan, `RUNE_DIRS_ROOT` app dan jembatan baru, tanpa data OpenCode
  pengguna; proyek uji di `$TMPDIR`):**

  | Skenario | Hasil |
  |---|---|
  | Boot | OK. Urutan sama dengan §3.1 kontrak (info → 7 bacaan pertama → location → SSE → bacaan per lokasi → prefetch 6 session). `GET /api/session` 354 ms (menunggu `session/list` agent), sisanya ≤ 4 ms. Composer menampilkan agent "Devin" dan model "Devin / Devin". Tidak ada toast error; log app tanpa error dari server |
  | Prefetch WARM | 6 `GET …/message` tanpa header: 4 session Devin yang belum dimuat → 503 (tanpa `session/load`), 2 session milik jembatan → 200 dari store |
  | Session baru + 3 giliran teks | OK: `POST /api/session` dijawab setelah `session/new` (±1,1 s), prompt langsung `{data: InboxItem}`, teks streaming tampil, judul diganti Devin (`session.renamed`), markdown list tampil. Urutan event: enqueued → execution.started → delivered → step.started → first-token → text.* → step.streamed → step.ended → usage.updated → execution.succeeded |
  | Restart app **dan** jembatan, lanjutkan session yang sama (B1) | OK: riwayat dari store di disk, prompt ke session `Unloaded` → `session/load` (replay dibuang) → `session/prompt`; Devin menjawab pertanyaan tentang giliran pertama dengan benar (konteks agent terjaga) |
  | Buka session lama Devin (dari pencarian sesi) | OK: hover → 503; buka eksplisit (dengan `X-OpenCode-Capabilities`) → `session/load` 490 ms → 200; pesan user + "Thought" tampil |
  | Stop sebelum ada output (tambahan) | OK: `interrupt` → `{interrupted:true}`, `session/cancel`, `step.failed` + `execution.interrupted`, lalu app memanggil `wait` (204), `revert/stage`, `revert/commit`; prompt kembali ke composer, pesan disembunyikan dari store |
  | Tutup semua (SIGTERM app + jembatan) | `pgrep -fl "devin acp"` kosong: Devin keluar sendiri saat stdin-nya tertutup |
  | Keamanan | tanpa auth → 401, `Host: evil.com` → 403, `/api/info` juga butuh auth |

- **R7 (C6/C7):** `client-mcp` 404 dicoba ulang sekali per ±60 s (tidak rapat); `browser/attach` 404 dijawab <1 ms dan tidak
  menunda prompt (jeda create→prompt seluruhnya dari `session/new`). Diputuskan: 404 tetap (dicatat di kontrak §11).

### Penyimpangan dari plan / kontrak

- **Izin di Fase 1 ditolak otomatis:** `session/request_permission` dijawab dengan opsi `reject_once` (dock izin baru ada di Fase 2),
  agar Devin tidak menjalankan perintah tanpa persetujuan dan turn tidak menggantung. Dicatat di `bridge.rs` `agent_request`.
- `session_info_update` → `session.renamed` sudah diimplementasikan (plan menaruhnya di Fase 2) karena judul sidebar sebaliknya kosong.
- `POST …/interrupt`, `revert/stage|commit`, `experimental/session/:id/wait`, `DELETE/PATCH …/inbox/:id`, `PATCH`/`DELETE /api/session/:id`
  sudah ada dalam bentuk minimal (W/M di kontrak). Pembersihan tool/izin saat cancel tetap Fase 2.
- `DELETE /api/session/:id` melupakan session di jembatan (tombstone di peta) dan memanggil `session/close`, **tidak** menghapus
  riwayat Devin (`session/delete`); dipilih yang lebih aman, perlu keputusan reviewer.
- `/api/project` berisi semua folder dari `session/list` Devin (bukan hanya yang dibuka); Home tetap hanya menampilkan proyek yang
  dipakai (app menyaring sendiri).
- Hanya folder daun `acp-bridge/devin/` yang 0700; induknya (`acp-bridge/`) dibuat `create_dir_all` dengan izin bawaan.

### Masalah terbuka / risiko

- Belum diuji manual: session `isLocked` (prompt → 409), `DELETE` session, antrean saat sibuk (steer/queue), agent mati di tengah
  turn, `AuthRequired`, `GET …/message/:id`, `view`. Semuanya ada kodenya; uji Fase 2/3.
- `session/close` saat jembatan keluar belum ada (keluar saat stdin EOF / parent hilang adalah Fase 3); saat ini jembatan berhenti
  hanya bila dibunuh, dan Devin ikut keluar karena stdin-nya tertutup.
- Agent yang mati tidak dijalankan ulang; jembatan tetap melayani bacaan, prompt gagal dengan pesan jelas.
- Daftar session memuat session Devin nyata milik pengguna (data lokal Devin, bukan data OpenCode); tidak bisa diisolasi tanpa
  akun Devin terpisah.
- `scripts/clippy.sh` merah di main karena error lama di crate lain (lihat Verifikasi).

### Pertanyaan untuk reviewer

1. `DELETE /api/session/:id`: cukup lupakan di jembatan (sekarang) atau juga `session/delete` di Devin?
2. Error clippy lama di crate lain: ditangani di luar branch ini, atau perlu diperbaiki sebelum lanjut?
3. Auto-reject izin di Fase 1 dapat diterima sebagai sementara?

### Saran untuk Fase 2

- Simpan tool_call per session (peta `toolCallId` → `call_…`) di `Live`, karena request izin Devin hanya membawa `toolCallId`.
- Perluas `TurnEvent::Boundary` menjadi event tool sendiri; `step` turn sudah menutup blok teks saat tool datang.
- Skenario izin pakai perintah shell yang tidak "aman" (mis. `touch`), karena mode `accept-edits` tidak meminta izin untuk edit.
