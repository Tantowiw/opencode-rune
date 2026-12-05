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

### Perbaikan setelah review Fase 1 — 4 Des 2026

Commit `fc5741eb` fix(acp): Fase 1 review fixes. Status per temuan:

| Temuan | Perbaikan |
|---|---|
| M1 DoS sebelum auth | Head dibaca byte demi byte dari buffer dengan batas 64 KiB (431) dan tenggat 10 s sejak byte pertama (slowloris); `Host` + Basic auth dicek dari head **sebelum** body dibaca (401 lalu koneksi ditutup, body tak pernah dibaca); body ≤ 8 MiB (413), tenggat body 30 s; chunked dengan `checked_add`; maks 64 koneksi (lebih → 503); `set_write_timeout` 10 s (juga untuk SSE); user Basic wajib `opencode`. Diuji: tanpa auth + body 20 MB → 401, body 9 MB → 413, header 70 KB → 431, user lain → 401 |
| M2 password ke agent | `env_remove` `OPENCODE_ACP_PASSWORD` dan `OPENCODE_SERVER_PASSWORD` saat spawn; stdin jadi jalur utama (env hanya bila stdin terminal/kosong). Diuji: `ps eww` proses `devin acp` tanpa variabel itu (kontrol: `HOME=` ada) |
| M3 create | ID ada → `Wait::Create` (Active langsung, Creating saat selesai); `session.created` baru disiarkan setelah `session/new` berhasil; gagal → session dibuang + 503, ID yang sama bisa dibuat ulang; agent tak terjangkau → 503; `AGENT_WAIT` 12 s; ID klien divalidasi (`ses_` + ≤ 60 alfanumerik, selain itu 400) |
| M4 state machine | `link.rs` (`Link` + `step`, `Creating::{AwaitingAgent, Requested{rpc}}`, `Loading::{Queued, Requested{rpc, replay}}`, jawaban hanya berlaku untuk rpc yang tercatat); `list.rs` (`ListState` + `step`, waktu datang sebagai data event); `rpc.rs` (`Pending` + `step` dengan `Limit::{Unbounded, Until}`, `reserve()` agar id tercatat di transisi yang sama); `Transcript::{Absent, Stored, Held{record: Bridge/Replay}}` + `step_transcript` menggantikan `meta.owned`; `TurnEffect` membawa id asisten dan `Finished{live}`; `Ended` hanya untuk rpc turn itu; `Cancelling{deadline}` diakhiri `Tick` (10 s) |
| M5 tulis blocking | Thread penulis + channel; gagal tulis → `Incoming::WriteFailed` → agent dianggap hilang |
| M6 filter daftar | `archived=true` → `[]`; `search=` (judul, tanpa beda huruf besar); `directory=` (proyek canonical); `limit` (≤ 500). Diuji dengan curl |
| Minor | `Wait::Page` → 404 bila session dihapus; id pesan replay deterministik (diuji: dua kali load, id sama; satu tabrakan seed ditemukan dan diperbaiki); Stop memarkir queue (`Gate::Parked`), steer jalan sebagai eksekusi baru; interrupt saat Creating/Loading menarik steer yang menunggu (`session.inbox.cancelled`); stdout agent dibaca `read_until` + lossy, Eof → `stop()`; id `ses_` divalidasi, file transkrip hilang → `Absent` (bukan kosong); `admit` membaca transkrip dulu (prompt ulang tak terkirim dua kali); baris robek tanpa `\n` ditangani saat menambah; kunci `bridge.lock` (`File::try_lock`, diuji: bridge kedua gagal sebelum mencetak port); `canonicalize` di-cache per direktori dan awalan `\\?\` dibuang; perintah izin dan stderr agent tidak lagi ditulis ke log; `DELETE …/revert` (`session.revert.cleared`) dan `revert` di info; pesan error agent tidak pernah kosong; lampiran (`files`) dipetakan ke konten ACP (`image` / `resource` / `resource_link`) |
| Nit | `checked_add`; user Basic; kontrak §12 diperbaiki; folder induk dibuat 0700 (`DirBuilder::mode`); asumsi token di-komentar |
| Ditunda | Loop tak berakhir / jembatan yatim saat parent mati → Fase 3 (dikomentari di `bridge.rs`) |

Kontrak diperbarui: §12 (`apply_idle`), syarat R9, gerbang R10 (nol diagnostik di path yang disentuh; cek `dev` upstream sebelum PR),
koreksi R11 (tanpa `reject_always`).

## Fase 2 — 4 Des 2026

- **Status:** selesai.
- **Commit:** `18f3fec2` feat(acp): Fase 2 tool calls, diffs, plans, permission dock, stop cleanup, queued prompts; commit laporan ini.
- **File baru:** `crates/acp-bridge/src/{tools,permission}.rs`. **Diubah:** `stream.rs`, `prompt.rs`, `replay.rs`, `turn.rs`, `bridge.rs`,
  `routes.rs`, `lib.rs`, `docs/acp-contract.md` (§9.5). Total crate 4 092 baris, file terbesar 449.

### Yang dibangun

- **Tool call** (`tools.rs`, mesin 6 `Pending → Running → Completed / Failed / Cancelled`): `tool_call`/`tool_call_update` digabung
  per `toolCallId`; nama dari `_meta["cognition.ai/inferenceToolName"]` lalu `kind`. `read {path}`, `shell {command, description}`
  (metadata `output`, lalu `status:"exited"`, `exit`), `grep`, `webfetch`, `todowrite`, lainnya apa adanya. Edit → `edit {path,
  oldString, newString}` dengan isi file penuh bila ≤ 256 KB (tanpa `metadata.files`, tanpa generator diff); file baru → `write
  {path, content}`; beberapa diff → beberapa part. Path relatif terhadap folder session (dua ejaan: `/var/…` dan `/private/var/…`).
  Event: `input.started` → (`input.ended` + `called` saat jalan) → `progress` (keluaran shell) → `success` / `failed`
  (`aborted` bila ditolak). Store ditulis dulu.
- **Plan** → part `todowrite` (`called` + `success` sekaligus, satu part per update `plan`).
- **Izin** (`permission.rs`, mesin 7 `Asked → Replied / Cancelled`): `permission.asked {id, sessionID, action, resources, save?,
  source}` dari tool call yang tersimpan; balasan `once`/`always`/`reject` → `allow_once` / `allow_always` pertama (Devin:
  `allow_session`) / `reject_once`, fallback `cancelled`; `permission.replied` setiap kali; `GET …/permission` otoritatif.
  Pengganti R11 (penolakan otomatis Fase 1 dihapus).
- **Akhir turn:** izin yang masih menunggu → `cancelled` + `permission.replied`; tool yang masih terbuka → `failed`
  (`Step interrupted`).
- **Antrean:** steer dan queue dikirim setelah `end_turn` dalam eksekusi yang sama; setelah Stop queue diparkir sampai sebuah run
  selesai sendiri; `PATCH …/inbox/:id` ke steer langsung memompa.
- **`usage_update`** → `session.usage.updated {cost: 0}` (tanpa duplikat subagent); `session_info_update` → `session.renamed` (sudah
  dari Fase 1).
- **Replay** menampilkan tool call (status akhir, tanpa diff karena hilang di replay Devin; edit tampil sebagai baris file).

### Verifikasi (mode Drive → proxy pencatat → jembatan, data app dan jembatan baru, proyek uji di `$TMPDIR`)

| Skenario | Hasil |
|---|---|
| Devin membaca file | OK: baris "Read hello.py" |
| Devin mengedit file | OK: kartu `hello.py +1 −1`, dibuka menampilkan diff berwarna dengan konteks file |
| Devin membuat file baru | OK: kartu `notes.txt +1` |
| Daftar todo | OK: pill todo ("Run `touch allowed.txt`") tampil selama run; 3 part `todowrite` di store |
| Izin diterima | OK: dock "Permission required · shell · <perintah>" dengan Deny / Allow always / Allow once; Allow once → file dibuat, dock tertutup |
| Izin ditolak | OK: Deny → tool gagal, file tidak dibuat, Devin menjelaskan, turn selesai (K12) |
| Stop di tengah tool (`sleep 40`) | OK: "Interrupted", proses `sleep` tidak tersisa |
| Stop saat izin menunggu (via `POST …/interrupt`, yang dikirim tombol Stop) | OK: `tool.failed` → `permission.replied {reply:"reject"}` → `step.failed` → `execution.interrupted`; dock tertutup; `GET …/permission` kosong. Catatan: saat dock tampil, composer (dan tombol Stop) diganti dock, jadi uji ini memanggil endpoint langsung |
| Kirim susulan saat sibuk | OK: "Pending", `GET …/inbox` berisi item, terkirim setelah turn selesai dan dijawab |
| Restart jembatan + app | OK: part tool (edit/write) tetap ada dari store, dock izin baru tampil benar |
| Tutup semua | `pgrep -fl "devin acp"` kosong |

- `cargo clippy -p acp-bridge --all-targets -- -D warnings`: bersih. `scripts/guardrails.sh`: `ok (11/11)`.
- `scripts/clippy.sh` (R10): nol diagnostik di path yang disentuh (`crates/acp-bridge`, `launch/acp_bridge.rs`, `launch/mod.rs`,
  `lib.rs`). Total 489 error lama vs 408 di Fase 1. Selisihnya karena cargo berhenti di crate gagal pertama: titik berhentinya
  berbeda tiap run, jadi lebih banyak crate lama yang ter-lint. Ini mendukung catatan review bahwa hitungan total adalah penjaga
  yang lemah.

### Penyimpangan

- `permission.asked` tanpa `message` dan `metadata.input` (plan §4.3 menyebut `metadata.input`): rekaman OpenCode tidak memakainya,
  dan dengan keduanya dock menampilkan perintah dua kali. Kontrak §9.5 diperbarui.
- `session.usage.updated` hanya membawa `cost: 0` saat `usage_update` (token tetap dari `step.ended`).
- `session.tool.progress` hanya untuk keluaran shell; tool lain tidak punya progres yang berarti dari Devin.

### Masalah terbuka

- Tool Devin yang tak dikenal tampil dengan nama aslinya (mis. "Used get_output").
- Izin untuk edit/tulis file tidak pernah muncul di mode `accept-edits` (R6); jalur `action: edit` belum teruji live.
- Saat dock izin tampil, Stop dari UI hanya lewat jalan pintas/Esc; perilaku app, bukan jembatan (belum diselidiki).
- `metadata.exit` hanya ada bila Devin melaporkan `terminal_exit` sebelum `completed` (dua perintah pertama di uji tanpa `exit`).

### Saran untuk Fase 3

- Plugin `plugins/acp` + alias exe, keluar saat stdin EOF / parent hilang (loop sekarang tak berakhir), `session/close` saat keluar.
- Spike `session/delete` (R9) dan uji session terkunci sebelum implementasi.

## Fase 2.1 — 4 Des 2026

- **Status:** selesai. Catatan proses dari review diterima: Fase 1.1 dan Fase 2 sebelumnya digabung tanpa berhenti; fase ini
  hanya perbaikan, lalu berhenti.
- **Commit:**
  - `2f71ca69` fix(acp): permission allowlist, resources and cancel; tool input limits, per-message budget, tool states carry their data
  - `603af449` fix(acp): stop honours resume, end_turn while cancelling is interrupted, gate has a failed-run event
  - `c44907a7` fix(acp): link carries the agent session id, agent state carries the process; tolerant transcript reads, coalesced map writes, cached git check
  - `adea8e33` fix(acp): cap page bytes under the app's read limit; grep permission names its pattern, relative path
  - commit laporan ini (docs(acp): Fase 2.1 report, contract R9 note and limits)

### Per temuan

| # | Perbaikan |
|---|---|
| 1 | "Always" hanya memilih `optionId` dari allowlist berurutan `["allow_session", "allow_always"]`; `save` dihitung dari pemilih yang sama; tidak ada → tidak ditawarkan, dan balasan "always" jatuh ke `allow_once` |
| 2 | Teks part ≤ 256 KB (`write` lebih besar → `{path}`; `edit` → potongan `rawInput` bila muat, lalu `{path}`); anggaran input 4 MiB per pesan asisten (`Live.budget`, `tools::fit`), sesudahnya hanya nama ≤ 1 KB; keluaran ≤ 256 KB; input dikirim sekali (`input.ended` tidak dikirim, app tidak membacanya); `raw.diffs` dibuang setelah tool selesai; tanpa clone di `finish`. Tambahan: halaman pesan ≤ 16 MiB |
| 3 | `resources` dari semua part (`command`/`url`/`pattern`/`path`, kosong dibuang); aksi selain shell/file membawa `metadata.input = rawInput` |
| 4 | Stop: setiap izin yang menunggu langsung dijawab `cancelled` + `permission.replied` (tool-nya gagal lebih dulu); `request_permission` saat Cancelling langsung `cancelled`; balasan HTTP untuk izin yang tidak lagi menunggu → 404 |
| 5 | `tool_call_update` dengan id tak dikenal diabaikan; part baru untuk tool yang sudah selesai ditulis dengan status akhirnya (`ToolState::catch_up`) |
| 6 | Tool terbuka saat `end_turn` → Completed; urutan saat cancel `tool.failed → permission.replied → step.failed → execution.interrupted` (terverifikasi di rekaman) |
| 7 | `end_turn` yang datang saat Cancelling → Interrupted (gate tidak dibuka) |
| 8 | `interrupt` membaca `resume`: dengan `resume=true` gate `Parked` (steer lanjut, queue parkir), tanpa itu `Halted` (tidak ada yang jalan sampai prompt baru, `GateEvent::Admitted`) |
| 9 | Progress hanya untuk part `shell` |
| 10 | Transkrip dibaca dengan `read_until` + `from_slice`; baris rusak dilewati, pembacaan lanjut; dedupe O(n) dengan indeks |
| 11 | Peta tidak lagi ditulis (dengan `sync_all`) per perubahan: ditandai `MapSave::Due` dan ditulis sekali pada tick berikutnya (≤ 0,5 s); status `.git` per proyek di-cache saat proyek dikenal |
| 12 | `ToolState::{Pending, Running{exit}, Completed{exit}, Failed{rejected}, Cancelled}` (field `exit`/`rejected` di samping enum dihapus); `AskState::Asked{request, options}`; `GateEvent::RunFailed` terpisah (plus `Stopped{resume}` dan `Admitted`); `Link` membawa `acp` di setiap varian kecuali `Creating` (`Session.acp` dihapus, `Session::acp()` dari link); `AgentState::{Initializing, Ready, AuthRequired}{process}` (field `Option<Process>` dihapus) |
| 13 | Kontrak R9: hapus saat turn hidup → cancel + jawab izin tertunda dulu |

Yang tetap ada dan alasannya: `Option<i64>` di dalam `Running{exit}`/`Completed{exit}` adalah data (kode keluar belum/tidak
dilaporkan), bukan penanda state; `Ask.tool` (id tool call yang ditanyakan) adalah data; `AgentEffect::Unusable{stop: Option<Process>}`
adalah data efek (proses yang perlu dihentikan, tidak ada bila belum pernah jalan).

### Verifikasi (live, data terisolasi: `RUNE_DIRS_ROOT` app dan jembatan baru)

Log RPC ke agent diambil dengan pembungkus `devin` di `$TMPDIR` yang mencatat setiap baris stdin/stdout; kasus yang tidak
bisa dipicu dari Devin asli memakai agent ACP palsu (skrip Bun di `$TMPDIR`, tidak di-commit).

| Skenario | Hasil |
|---|---|
| Allow always (Devin asli) | Log: `{"outcome":{"outcome":"selected","optionId":"allow_session"}}` terkirim untuk opsi Devin `allow_once, allow_session, allow_always, allow_always_global, switch_bypass, reject_once` |
| Opsi tanpa `allow_session`/`allow_always` (palsu: `allow_once, allow_always_global, switch_bypass, reject_once`) | Dock hanya Deny dan Allow once; `permission.asked` tanpa `save` |
| Stop saat izin menunggu, lalu `POST …/reply` | Reply → **404**; log agent: `{"outcome":{"outcome":"cancelled"}}` untuk request itu (tidak ada `selected`); event `tool.failed → permission.replied → step.failed → execution.interrupted`; dock tertutup |
| Write 1 MB (palsu) | Part `write {path}` saja; halaman pesan 1 075 byte; session dibuka ulang setelah restart jembatan + app |
| 25 write × 200 KB dalam satu pesan (palsu) | 20 part penuh (4,1 MB), 5 terakhir `{path}` (anggaran 4 MiB) |
| Izin webfetch (palsu) | `action: webfetch`, `resources: ["https://example.com/docs"]`, `metadata.input` = rawInput |
| Izin grep (palsu) | Tampil dengan resource tidak kosong (setelah perbaikan urutan: `pattern` sebelum `path`, path relatif) |
| Ulang skenario Fase 2 (Devin asli) | Todo (3 part `todowrite`, pill tampil), edit `hello.py` (kartu diff), write `new.txt` lewat tool write, izin diterima (`allow_once` di log) dan ditolak (`reject_once`, direktori tidak dibuat), Stop di tengah `sleep 40` (proses hilang, "Interrupted"), susulan saat sibuk ("Pending", lalu terkirim setelah Stop karena app mengirim `resume=true`, dijawab "OK"). Baca file: pada sesi ini Devin memilih `cat` lewat shell, bukan tool read (dipilih agent; tool read sudah terverifikasi di Fase 2) |
| Tutup semua | `pgrep -fl "devin acp"` kosong |

- `cargo clippy -p acp-bridge --all-targets -- -D warnings`: bersih. `scripts/guardrails.sh`: `ok (11/11)`. Crate 4 339 baris,
  file terbesar 475.

### Masalah terbuka

- Batas 16 MiB per halaman bisa membalas lebih sedikit dari `limit` dengan `cursor.next`; riwayat lanjut lewat cursor, tetapi
  `window_read` app menganggap halaman yang lebih pendek dari permintaan sebagai lengkap (`apps/desktop/src/session/pages/mod.rs:583`).
  Hanya terjadi bila 12 pesan berisi > 16 MiB input tool.
- Uji write 1 MB dan izin webfetch/grep memakai agent palsu, karena Devin asli tidak bisa diminta menghasilkannya dengan andal.
- `metadata.input` untuk aksi non-shell/file belum terlihat di dock untuk tool Devin asli.

### Perbaikan reviewer setelah Fase 2.1 — 4 Des 2026

Dikerjakan langsung oleh reviewer (Claude) atas temuan review Fase 2.1 (Mythos 5.2 High + uji langsung). Satu commit
`fix(acp): review fixes after Fase 2.1`.

| Temuan | Perbaikan |
|---|---|
| M1 anggaran dipotong ulang tanpa refund; part yang sudah di-slim di-fit ulang tiap update | \`tools::Part { id, name, input, source, cost }\`: \`source\` = digest input asal, \`cost\` = biaya di anggaran. Input berubah → biaya lama dikembalikan dulu, lalu di-fit; \`session.tool.called\` hanya dikirim bila yang tersimpan berubah. \`fit()\` mengembalikan \`(Value, cost)\`. Replay juga mengembalikan biaya input lama sebelum fit ulang |
| M2 peta tertunda bisa hilang saat jembatan mati | \`save_map_now()\` untuk perubahan struktural: session dibuat (\`created\`), dihapus (\`delete\`), proyek baru (\`create\`). View/rename/waktu turn tetap digabung per tick |
| M3 halaman pendek karena \`PAGE_BYTES\` | Batas byte halaman dihapus: halaman selalu \`limit\` pesan (lebih sedikit hanya di akhir riwayat). Halaman > 32 MiB ditangani app (\`TooLarge\` → \`shrink_limit\`, \`apps/desktop/src/session/pages/worker.rs:134-138\`); input tool sudah dibatasi per pesan |
| m1 interrupt kedua saat Cancelling diabaikan | Gate tetap di-step (\`Stopped { resume }\`) selama turn belum Idle; cancel hanya bila \`stoppable\` |
| m2 Halted + PATCH ke steer macet | \`inbox_delivery\` ke \`steer\` → \`GateEvent::Admitted\` |
| m3 \`resume:false\` dari rewrite antrean membuka Halted | \`admit\` step \`Admitted\` hanya bila \`body.resume != false\` |
| m4 resource kosong / \`metadata.input\` tanpa batas | \`find_map\` melewati string kosong; \`metadata.input\` lewat \`tools::fit\` dengan batas \`PART_LIMIT\` |
| m5 hapus saat turn hidup | \`delete\` mengirim \`TurnEvent::Cancel\` dulu (session/cancel + izin tertunda \`cancelled\`) |
| m7 batas per part mengukur JSON ter-escape | Batas per part mengukur teks mentah (\`text_len\`); anggaran tetap JSON terkirim |
| n2 once/reject per kind | \`optionId\` persis dulu, lalu per kind dengan mengecualikan id \`*global*\` / \`*bypass*\` |
| n3 fallback always → once tetap \`reply:"always"\` | Event \`permission.replied\` memakai \`"once"\` bila tidak ada opsi aman |
| **Baru (ditemukan saat uji M2)** | Session milik jembatan yang mati **sebelum prompt pertama** tidak punya file transkrip → setelah restart dianggap \`Absent\`, \`session/load\` ke Devin gagal "Session not found" (Devin tidak menyimpan session yang belum pernah di-prompt), session tak bisa dipakai. Perbaikan: \`created()\` menulis file transkrip kosong sebelum peta; mesin \`Link\` mendapat \`LinkEvent::Renew\` (\`Unloaded\`/\`Failed\` → \`Creating(AwaitingAgent)\`, efek \`Renew { old }\`); \`pump\` memakainya untuk session milik jembatan tanpa pesan user (\`Session::never_prompted\`), jadi session dibuat ulang dengan \`session/new\` |

Ditunda (tercatat): m6 keluaran tool belum masuk anggaran; m8 kerja berat di event loop (\`describe\`/\`shown\` clone);
n1 \`Process.writer: Option\`, \`Ask.tool\` kosong, \`Replay.acp\` kosong; n4 status \`.git\` tidak disegarkan. Gagal \`session/new\`
saat Renew menghapus session kosong itu tanpa menggagalkan prompt yang menunggu secara eksplisit (kasus tepi).

**Verifikasi (live ke Devin asli, data terisolasi, log RPC lewat pembungkus \`devin\`):**
- Allow always → \`{"outcome":"selected","optionId":"allow_session"}\`; Stop saat izin menunggu → agent menerima \`cancelled\`,
  reply sesudahnya 404, urutan \`tool.failed → permission.replied → step.failed → execution.interrupted\`.
- Halted (interrupt tanpa resume) → antrean tetap; prompt baru jalan lalu antrean terkirim. Halted lalu PATCH ke steer →
  langsung jalan tanpa prompt baru (m2).
- Create lalu \`SIGKILL\` jembatan seketika → setelah restart session ada (200) dan prompt pertama berhasil (Renew, \`session.created\`).
- Ulang skenario Fase 2: edit (kartu \`edit {path, oldString, newString}\`), izin shell, Stop di tengah izin, keamanan
  (401/413/431/400, password tidak ada di env agent); balasan izin kedua sekarang 404.
- \`GET …/message?limit=2\` → 2 pesan + \`cursor.next\`.
- \`cargo clippy -p acp-bridge --all-targets -- -D warnings\` bersih, build \`dev-fast\` lolos, \`scripts/guardrails.sh\` 11/11; tidak ada
  \`devin acp\` tersisa.

## Fase 3 — 4 Des 2026

- **Status:** selesai. Dikerjakan langsung oleh Claude (reviewer) atas permintaan pengguna ("eksekusi disini").
- **File baru:** `crates/acp-bridge/src/admin.rs`, `plugins/acp/{plugin.toml, app.js, machine.js, init.js, locales/en.json}`.
  **Diubah:** `crates/acp-bridge/src/{agent,bridge,lib,list,load,payload,routes,rpc}.rs`,
  `apps/desktop/src/plugin_host/services/process.rs`. Crate 4 774 baris, file terbesar 512.

### Yang dibangun

| Bagian | Isi |
|---|---|
| Plugin `plugins/acp` | Bagian app: sumber server **"Agents (ACP)"** dengan entri **Devin**; menjalankan `opencode-desktop --acp-bridge` lewat `Process.Spawn` (password di baris pertama stdin, `keepStdin`), membaca port dari stdout, menunggu `/api/info` lalu `/acp/status`, memantau status tiap 10 s. `connect(id)` (Authenticate di Home / Sign in di tab) menyalakan ulang jembatan yang gagal atau menjalankan login. State machine eksplisit di `machine.js` (`stopped → starting → ready / auth → signingIn → ready`, `→ failed`), tiap kejadian membawa `attempt`. Bagian window: baris di Settings › Servers (indikator kesehatan, nama, badge ACP, keterangan) |
| Alias program | `resolve_program`: `"opencode-desktop"` → `std::env::current_exe()` dengan environment login shell (agar `devin` ditemukan) plus `RUNE_DIRS_ROOT` milik app (agar data jembatan ikut folder data app, termasuk run Drive) |
| Keluar bersama app (mesin 11) | `admin::watch_stdin`: stdin jembatan tertutup → `Event::Quit` → `Life::Closing { deadline }`: turn berjalan dibatalkan, session aktif `session/close`, peta ditulis; loop berakhir saat semua close terjawab atau 2 s; agent dihentikan. Stdin tertutup juga saat app crash / di-kill, jadi tidak ada proses yatim |
| Login | `AgentState::Authenticating`; `GET /acp/status` (`starting / ready / auth / authenticating / failed` + pesan); `POST /acp/authenticate` → ACP `authenticate {methodId}` (metode pertama bertipe agent, Devin: `devin-browser`), dijawab saat selesai (≤ 300 s). `auth_required` (`-32000`) dari `session/new` **dan** `session/list` memindahkan agent ke `AuthRequired` |
| Hapus (R9) | Spike Devin: `session/delete` ≤ 14 ms, idempoten (hapus ulang / id tak dikenal → `{}`), bisa untuk session aktif, `session/load` sesudahnya → `-32016`. Implementasi: session terkunci → 409; turn berjalan dibatalkan dulu (izin tertunda `cancelled`); belum dibuat di agent → dilupakan (204); agent tanpa `sessionCapabilities.delete` → 501; agent tidak Ready → 503; selain itu `session/delete` (10 s), dijawab 204 setelah agent menjawab (`-32002` dihitung sukses), error → 502 / waktu habis → 504 dan session **tetap** (app mengembalikannya dengan toast) |
| Pemilih folder | `GET /api/fs/list` (dipindah dari Fase 1): isi folder (maks 5 000), path absolut, folder berakhiran `/`, `~` dan `~/…` diekspansi ke HOME |
| Validasi | `POST /api/session` di folder yang tidak ada → 400 (Devin menerima `cwd` apa pun) |

### Verifikasi

**Jembatan (uji HTTP langsung, data terisolasi):**
- `/acp/status` Devin asli → `ready`, `signIn: true`.
- Hapus session uji di Devin asli → 204 dalam 15 ms; `GET` sesudahnya 404; hilang dari peta; **tidak lagi ada di `session/list` milik Devin sendiri**.
- Stdin jembatan ditutup → keluar kode 0 dalam 152 ms, tidak ada `devin acp` tersisa.
- Login dengan agent ACP palsu (agar login Devin pengguna tidak terganggu): status `auth`, create 503 dengan pesan sign-in, `POST /acp/authenticate` → 204 (802 ms), status `ready`, create 200.
- `fs/list`: `~` (140 entri), `~/Documents`, path absolut → 200; folder tak ada → 404; create di folder tak ada → 400.

**App ujung ke ujung (mode Drive, `RUNE_DIRS_ROOT` terisolasi, tanpa `--server`):**
- Saat app dibuka plugin otomatis menjalankan jembatan + `devin acp`; app tersambung (6 koneksi TCP ke jembatan); data jembatan ada di folder data app yang terisolasi.
- Home menampilkan server **Devin [ACP]** bertitik hijau beserta daftar session Devin; Settings › Servers menampilkan barisnya.
- **Add project** di server Devin membuka dialog "Open project · Devin" yang menelusuri folder lewat jembatan; proyek uji ditambahkan.
- Session baru di proyek itu: composer menampilkan agent/model "Devin"; prompt → Devin menjawab "pong from devin." di timeline; judul session dan hitungan token tampil.
- Tutup app (SIGTERM) → jembatan dan `devin acp` hilang. Kill paksa app (SIGKILL) → juga hilang.
- Buka app lagi → session lama ada di daftar Devin; dibuka → riwayat tampil ("pong from devin.", "Devin · 2s · 28.7 tok/s").
- Log app: tidak ada error dari plugin ACP.
- `cargo clippy -p acp-bridge --all-targets -- -D warnings` bersih; nol diagnostik clippy di `plugin_host/services/process.rs`;
  `scripts/guardrails.sh` 11/11; build `dev-fast` lolos.

### Catatan dan masalah terbuka

- **Riwayat Devin pengguna:** uji Fase 1–3 membuat beberapa session uji di riwayat Devin CLI pengguna (judul seperti
  "Reply with exactly: pong…", "Create always-test.txt…", folder `proj*` di scratchpad). Session uji Fase 3 untuk hapus sudah
  dihapus; sisanya bisa dihapus dari app (menu session › Delete, yang kini juga menghapus di Devin).
- Login Devin asli (logout → Sign in lewat app) tidak diuji agar login pengguna tidak terputus; jalurnya diuji dengan agent palsu.
- Session terkunci (Devin.app membuka session yang sama) belum diuji langsung; kodenya menolak prompt (409) dan hapus (409).
- Entri plugin tidak menampilkan pesan kegagalan di barisnya (ditulis ke log `[acp]`); menu "Retry" belum ada — Authenticate/Sign in
  memanggil `connect`, yang menyalakan ulang jembatan yang gagal.
- Hanya Devin; preset agent lain dan pemilihan model/mode (`config_option`) tetap Fase 4.
- Ditunda dari review sebelumnya: m6 (keluaran tool belum masuk anggaran), m8 (salinan berat di event loop), beberapa nit.

### Perbaikan setelah review Fase 3 — 4 Des 2026

Review Mythos 5.2 High atas kode Fase 3 (5 Major, 11 Minor) dan dua item tertunda dari review sebelumnya; diperbaiki langsung.

| Temuan | Perbaikan |
|---|---|
| M1 quit normal / disable / `kill` plugin memakai SIGTERM, jalur keluar rapi tak jalan | \`admin::watch_signals\` (\`signal-hook\`, Unix): SIGTERM/SIGINT/SIGHUP → \`Event::Quit\`. Plugin: efek \`kill\` menutup stdin dulu, \`Kill()\` hanya bila masih jalan setelah 4 s; \`ctx.Disposing\` → \`dispose\` + \`source.Withdraw()\`. Windows (\`TerminateProcess\`) tetap hanya rapi lewat stdin |
| M2 turn dibatalkan tapi keluar sebelum selesai; prompt baru saat closing | \`quit()\`: gate \`Stopped{resume:false}\`, \`Cancel{deadline: now}\` lalu \`Tick(now)\` seketika (turn selesai, balasan parsial + \`idle\` tersimpan); route menolak non-GET dengan 503 selama closing |
| M3 \`watch_stdin\` selalu aktif (run dev dengan stdin \`/dev/null\` langsung keluar) | \`Config.parent: Parent::{Stdin, Detached}\`; stdin diawasi hanya bila password datang dari stdin |
| M4 cwd jembatan jadi "lokasi server" (\`/\` dari Finder; \`HOME\` kosong di Windows) | Lokasi = \`std::env::home_dir()\` (fallback cwd), dipakai \`/api/location\`, \`fs/list\` dan \`~\` |
| M5 \`fs_list\` memblok event loop | Dilayani di thread koneksi HTTP (\`http::connection\`, setelah auth), fungsi bebas \`payload::fs_list\` |
| m1 \`Life\` bukan mesin eksplisit | \`Life::{Serving, Closing{deadline, open}, Ended}\` + \`step_life\`/\`LifeEvent\`/\`LifeEffect\`; \`session/close\` terjawab → \`Closed\`; dispatch status agent lewat \`match\`, bukan string |
| m2 \`AuthStart\` dari Ready | Hanya dari \`AuthRequired\`; \`POST /acp/authenticate\` saat Ready → 204 |
| m3 \`auth_required\` dari load/prompt; list gagal mengunci 30 s | \`auth_needed()\` di \`on_loaded\` dan \`on_prompt_done\`; list pertama gagal → \`NotFetched\` |
| m4 pesan gagal sign-in hilang | \`AuthRequired { reason: AuthReason::{Asked, Failed(String)} }\` dipakai \`why()\`; plugin mencatat gagal sign-in |
| m5 delete | Cek \`caps\`/ready dulu baru cancel; inbox ditarik (\`session.inbox.cancelled\`) dan gate dihentikan; \`forget\` membuang dari antrean load + \`pump_loads\`; keputusan R9 (tanpa baca ulang \`isLocked\` / \`session/close\`) dicatat di kode |
| m6 symlink ke folder | Dilaporkan sebagai folder |
| m7 plugin tanpa restart; Devin tak terpasang → error tiap launch | Jembatan yang pernah up lalu mati dinyalakan ulang (maks 2× berturut, jeda 2/4 s); "could not start" → state \`absent\` (tidak di-list, log biasa) |
| m8 Memo baris | Kunci memuat \`healthy/checking/incompatible/version\` |
| m9 baris port terpotong antar chunk | Sisa baris per stream disimpan |
| m10 direktori relatif | 400 |
| m11 create gagal karena sign-in | Pesan \`why()\` agent |
| Nit | \`reason()\` 501/502/504; komentar batas proses untuk \`var_os("RUNE_DIRS_ROOT")\` |
| m6 lama (keluaran tool) | \`Tool::spend_output\`: keluaran yang selesai dihitung ke anggaran pesan (shell dua kali); lewat anggaran → 4 KB terakhir |
| m8 lama (salinan keluaran) | Progres shell dibandingkan dengan digest, bukan salinan 256 KB |

Tetap terbuka: locale plugin hanya \`en\` (fallback aman, isi sebelum PR); tombstone \`deleted\` terus tumbuh; Windows tanpa penanganan sinyal.

**Verifikasi:**
- Run dev (password env, stdin \`/dev/null\`) tetap hidup; \`/api/location\` = \`~\`; direktori relatif → 400.
- SIGTERM saat turn streaming → keluar 0 dalam 172 ms; store berisi \`user\`, \`assistant:error\`, \`idle:interrupted\`; peta \`idle ≥ busy\`; tidak ada \`devin acp\` tersisa.
- \`fs/list\` saat turn streaming → 200 dalam 0 ms.
- Regresi Fase 2 (keamanan, izin, Stop) dan Fase 3 (status, hapus di Devin, quit lewat stdin, login dengan agent palsu) lolos.
- App (Drive, terisolasi): plugin menjalankan jembatan; quit normal dan crash → bersih; Add project → chat ("pong from devin.") → restart → session lama + riwayat tampil.
- Jembatan di-kill saat app jalan → plugin mencatat "the bridge ended, starting it again" dan menjalankan jembatan baru.
- \`cargo clippy -p acp-bridge --all-targets -- -D warnings\` bersih; guardrails 11/11.

## Fase 2.5 — Review changes dan file viewer — 4 Des 2026

Dikerjakan langsung oleh Claude atas permintaan pengguna. Commit `a91570c7` (dan perbaikan di commit Fase 4).

- **`crates/acp-bridge/src/files.rs`** (baru): semua dilayani di thread koneksi HTTP, tidak pernah di event loop, dengan `git` dan disk pengguna, bentuk sesuai rekaman `opencode serve` 2.3.2 pada repo uji:
  - `GET /api/fs/read/<path>` → isi file (`application/octet-stream`), `FileNotFoundError` 404, batas 256 MiB.
  - `GET /api/fs/find` → file (dan folder kecuali `type=file`) dari `git ls-files` (atau walk terbatas di luar git), peringkat: awalan nama, nama, path, huruf berurutan.
  - `GET /api/fs/list` → kini **relatif terhadap lokasi** seperti server asli (pohon file membutuhkannya); entri di luar lokasi tetap absolut (pemilih folder).
  - `GET /api/vcs` → `{provider: "git", branch: {current, default}}`; `vcs/status`; `vcs/diff` (`mode=working|branch`, `untracked=folders`); `vcs/branch`.
  - `GET /api/session/:id/diff?from=` → diff per turn dari part `edit`/`write` yang tersimpan (`git diff --no-index` di thread sendiri).
  - `/api/location` → `project.vcs = "git"` untuk folder git (Review membacanya).
- **Verifikasi:** respons jembatan dibandingkan dengan rekaman server asli (vcs, status, diff 3 mode, branch, read relatif/absolut/404, find, location); diff per turn dengan edit Devin asli (`calc.py` modified, `notes.md` added). UI (Drive): setelah Devin mengedit `hello.py` di proyek git, panel **Review** menampilkan "Files Changed 1", Git changes +1 −1 dan diff split; **Open file** menampilkan pohon proyek (`.git`, `hello.py` bertanda M) dan isi file dengan syntax highlight; composer menampilkan branch `main`.

## Fase 4 — Model, thinking dan mode Devin — 4 Des 2026

- **`crates/acp-bridge/src/config.rs`** (baru):
  - Katalog dari `configOptions` ACP (kategori `model`, `thought_level`, `mode`): mesin `CatalogState::{Unknown, Probing{rpc}, Known}`. Dipelajari dari setiap `session/new` dan probe sekali (`session/new` di home lalu `session/delete` seketika), disimpan di peta (beserta default) agar start berikutnya langsung tersedia.
  - `/api/model` → 122 model Devin, tiap tingkat thinking sebagai *variant*; `/api/agent` → mode Devin sebagai agent dengan id dari namanya (`code`, `smart`, `ask`, `plan`, `bypass-permissions`; dipetakan balik ke `accept-edits` dst.). Keduanya, dan `/api/config`, menunggu katalog ≤ 8 s.
  - **Default Devin:** `/api/config` memberi satu dokumen `{info: {model: "devin/<default>"}}` dan default diletakkan pertama, sehingga composer yang tidak disentuh memakai model default Devin pengguna (bukan model pertama di daftar).
  - Pilihan per session: `SessionConfig { current, wanted, sync }`, mesin `Sync::{Synced, Sending}`. `POST …/model` dan `…/agent` (dan `POST /api/session`) menyimpan pilihan; sebelum prompt dikirim, pilihan yang berbeda dikirim **satu per satu** (model → thinking → mode) dengan `session/set_config_option`, dan balasan HTTP menunggu agent selesai, jadi prompt berikutnya pasti memakainya. Nilai yang ditolak agent (thinking yang tak didukung model) dibatalkan hanya untuk opsi itu.
  - `config_option_update`/`current_mode_update` (live maupun replay) memperbarui pilihan session; `/api/session/:id`, `step.started` dan halaman memakai mode/model yang benar-benar dipakai.
- **Verifikasi (log RPC):** urutan `session/new → set model → set thought_level (ditolak untuk SWE-2 Flash, dibatalkan) → set mode=ask → session/prompt`; turn berjalan sebagai `ask swe-2-flash-medium`; ganti di session aktif (SWE-2.1 / high / code) terkirim sebelum prompt berikutnya; probe dihapus dari Devin. UI: pemilih model menampilkan grup Devin + submenu Thinking (Default…Max); pemilih agent menampilkan Code/Smart/Ask/Plan/Bypass Permissions; draft baru memakai **Fusion (GPT-6.2 Sol High Thinking + SWE-2 Medium)** (default Devin pengguna) dan Devin menjawab.
- **Temuan saat uji:** versi pertama memilih model pertama di daftar ("Adaptive") untuk session baru — itu memakai kuota Devin, bukan paket ChatGPT pengguna, dan **kuota mingguan Devin pengguna habis** (pesan error Devin tampil rapi di timeline). Diperbaiki dengan default dari `/api/config`. Versi pertama juga mengirim set config bersamaan sehingga snapshot basi menimpa mode; diperbaiki dengan pengiriman berurutan.

**Regresi setelah Fase 2.5/4:** keamanan + izin + Stop (fase2), Allow always / Stop+reply 404 / Halted (fase21), hapus di Devin / quit lewat stdin / login agent palsu (fase3), mode dev / SIGTERM di tengah turn (fixes4), file+git (files25), alur UI Add project → chat → restart → riwayat — semuanya lolos. `cargo clippy -p acp-bridge --all-targets -- -D warnings` bersih; guardrails 11/11.

**Terbuka:** ditutup di bagian berikut.

## Item terbuka ditutup — 4 Des 2026

| Item | Perbaikan | Bukti |
|---|---|---|
| **Speed Devin** | Opsi \`speed\` Devin (\`standard\`, \`fast\`) masuk katalog; tiap model mendapat entri \`<model>@fast\` dengan \`experimental.speed {base, id, faster: true}\`, sehingga app menampilkannya sebagai kecepatan model itu (\`crates/session-view/src/pickers/speed.rs\`). Pilihan dipetakan ke \`set_config_option(speed)\` (urutan: model → thinking → speed → mode); default speed ikut di \`/api/config\` | Log RPC: \`speed=fast\`, lalu \`speed=standard\`; \`/api/session/:id\` menampilkan \`…@fast\`. UI: \`/speed\` ("Switch to the next model speed") memunculkan pill **Fast** di composer (pill disembunyikan saat standard, seperti app resmi) |
| **Locale plugin** | \`plugins/acp/locales\` kini 63 bahasa (set yang sama dengan plugin WSL); placeholder \`{{…}}\` dicek otomatis; nama produk/protokol (ACP, Devin, Agent Client Protocol) tidak diterjemahkan | 62 file baru, 0 placeholder salah; plugin termuat tanpa error |
| **Tombstone tumbuh** | Setiap daftar \`session/list\` yang terbaca lengkap (halaman terakhir, tidak terpotong batas) membuang tombstone untuk session yang tidak lagi dimiliki agent (\`Bridge::list_seen\`) | Hapus session → 1 tombstone; jembatan baru membaca daftar lengkap → 0 |
| **Windows / crash** | (a) Di Windows peta ditulis langsung (bukan per tick), karena \`TerminateProcess\` tak bisa ditangani. (b) Di semua OS, transkrip yang dibaca ulang dengan turn terbuka ditutup: balasan asisten → error \`aborted\`, tool terbuka → gagal, dan \`idle:interrupted\` ditambahkan; juga bila hanya prompt yang sempat tersimpan (peta mencatat session sedang berjalan). \`meta.idle\`/\`outcome\` diperbarui | \`SIGKILL\` jembatan di tengah streaming → restart: halaman \`idle:interrupted, user\`, info \`outcome: interrupted\`, \`idle ≥ busy\` |
| **Ditemukan saat uji** | Hapus session tepat setelah jembatan menyala menjawab 501 (kemampuan agent belum diketahui): kini menunggu agent siap (\`Wait::DeleteWhenReady\`, ≤ 12 s), cek "siap" sebelum "didukung" | Hapus setelah restart → 204 |

Regresi lolos (fase2, fase21, fase3, fixes4, files25, alur UI Add project → chat → restart → riwayat). Prompt uji memakai model default Devin (Fusion GPT) agar tidak menyentuh kuota Devin pengguna.

## Sinkron upstream, arsip, dan merge ke `dev` — 4 Des 2026

- `upstream/dev` (21 commit, termasuk pin Rune `e04d8e99`, fitur arsip/Unarchive di sidebar dan switcher, revert Justified text) digabung ke `feat/acp-client` **tanpa konflik**.
- Upstream kini memakai `GET /api/session?archived=true` (Show archived) dan Unarchive. Jembatan mendukung arsip: `PATCH /api/session/:id {archived}` disimpan di peta (`Meta.archived`, `time.archived`), event `session.archived` / `session.unarchived`, daftar arsip terpisah dari daftar biasa. Diuji: arsip → pindah ke daftar arsip; unarchive → kembali.
- Regresi setelah merge: fase2, fase3, alur UI (Add project → chat → restart → riwayat) lolos; guardrails 11/11; clippy `acp-bridge` bersih.
- `dev` di fork disamakan dengan `upstream/dev`, lalu `feat/acp-client` digabung ke `dev` lewat PR.

**Sinkron rutin berikutnya:** `git fetch upstream && git checkout dev && git merge upstream/dev && git push origin dev`. Perubahan fork ini sebagian besar file baru (`crates/acp-bridge`, `plugins/acp`, `docs/acp-*`) ditambah 3 edit kecil (`apps/desktop/src/lib.rs`, `launch/acp_bridge.rs` + `launch/mod.rs`, `plugin_host/services/process.rs`), jadi konflik jarang. Setelah merge, periksa endpoint baru yang dipakai app (`git diff <lama>..upstream/dev | grep '"/api/'`) dan jalankan uji regresi.

## Fase omp — agent ACP kedua — 4 Des 2026

- **Status:** selesai dan direview (Mythos 5.2 High: approve with changes; perbaikan di bagian akhir). Branch `feat/acp-omp`
  (worktree terpisah), di-rebase ke `feat/acp-client` `6b700995` (sudah termasuk arsip session). Plan rev 2 (di luar repo) direview Mythos 5.2 High; keputusan D1–D6
  ikut rekomendasi: D1 tunggu Fase 3, D2 hapus omp → 501, D3 omp tak terpasang → diam (`absent`), D4 kuota omp untuk uji
  dengan `--max-cost 2`, D5 semua agent mulai saat app dibuka, D6 tanpa MCP.
- **Kontrak:** `docs/acp-contract.md` §13 (O1–O13), dari rekaman JSON-RPC langsung ke `omp acp` 19.0.1.

### Yang dibangun

| Bagian | Isi |
|---|---|
| Izin sebelum call (O4) | omp mengirim `session/request_permission` **sebelum** `tool_call`. Call dibuat dari `params.toolCall` (seperti `tool_call`), jadi dock menampilkan jenis (`shell`/`edit`) dan resource (perintah, path) serta `source`. Operasi file tanpa `kind` (pindah/hapus di dalam edit) dengan `locations` → `edit` (`permission.rs`) |
| Penolakan (O8) | `AskState::Replied { decision }`: call yang ditolak di dock gagal sebagai `aborted` walau agent tidak menandainya (`permission::refused`, `stream.rs`) |
| Tool omp (O5–O7) | Nama tool dari `name`; kode keluar dari `rawOutput.details.exitCode`; `failed` dengan kode keluar → selesai dengan `exit` (seperti bash OpenCode) (`tools.rs`) |
| Replay (O12) | Batas pesan user dari `messageId` bila tanpa `clientMessageId`; waktu dihitung dari pembuatan session (`Replay::since`, `LinkEvent::Send { since }`), bukan 1970 |
| Daftar (O11) | `created` dari UUIDv7 id omp (`ids::uuid7_ms`), jadi id `ses_` stabil walau `updatedAt` berubah |
| Probe katalog (O13) | Agent tanpa `delete`: probe ditutup (`session/close`) dan dicatat di `Bridge::probes` (disimpan di peta, tidak ikut dibersihkan seperti tombstone, tidak pernah didaftarkan); probe yang sempat terbaca daftar dilupakan (`forget`) saat jawabannya tiba |
| Error agent (O2) | `data.details` menggantikan "Internal error" (omp: "No model selected. Use /login, …") (`rpc.rs`) |
| Judul | `--acp-bridge --title <nama> -- <perintah>` (`launch/acp_bridge.rs`): "omp", bukan "Omp" |
| Plugin | `plugins/acp/agents.js` (Devin, omp) dibaca `app.js`; `app.js` satu runner per agent (state machine `machine.js`, jembatan, antrean dispatch sendiri); `init.js` keterangan per agent (`row.detail.<id>`); 63 locale (`agent.omp`, `row.detail.devin`, `row.detail.omp`) |

### Verifikasi

**Jembatan + omp asli (HTTP, data terisolasi, `--max-cost 2`):**
- `/acp/status` `ready`; `/api/model` 30 model omp, default `omp/anthropic/claude-opus-5-5`; agent `default`, `plan`.
- Prompt baca + edit + tulis + shell `exit 3`: dock `{action: shell, resources: ["echo ok && sh -c 'exit 3'"], source}`;
  part `read`, `edit {path, oldString, newString}` (diff utuh), `write {path, content}`, `shell` `completed` dengan `exit: 3`.
- Pindah file di dalam edit: dock `{action: edit, resources: ["notes.txt"]}`; Reject → part `error` `aborted`
  "Tool call rejected by user (edit)".
- Hapus saat izin menunggu: 501 "omp can't delete sessions", izin **tetap** menunggu; Stop → `tool.failed → permission.replied
  → step.failed → execution.interrupted`.
- Tanpa kredensial: `session.execution.failed` dengan pesan omp "No model selected. Use /login, …".
- Session buatan klien omp sendiri: terdaftar dengan waktu pembuatan dari UUIDv7; dibuka → replay 3 pesan user terpisah,
  waktu 2026-12-04, tool `read`/`shell` completed, shell yang izinnya dibatalkan `error`.
- Probe: tercatat di `probes`, tidak terdaftar (setelah perbaikan race, lihat di bawah).

**App ujung ke ujung (Drive, `RUNE_DIRS_ROOT` terisolasi):** dua jembatan + `devin acp` + `omp acp` berjalan; Home menampilkan
**Devin** dan **omp** (badge ACP); Settings › Servers dua baris ("omp over the Agent Client Protocol"); Add project di omp →
draft `Default · omp / Claude Opus 5.5 · High` → prompt shell → dock "shell / echo from-omp && sh -c 'exit 3'" → Allow once →
"Ran 1 command", jawaban "done-omp"; quit → tidak ada proses tersisa.

**Regresi Devin (jembatan):** 244 model, default Fusion; prompt → "pong"; hapus → 204 (hilang dari Devin); tidak ada proses tersisa.

**Uji tambahan (setelah review, jembatan + omp asli):**
- Always allow → shell kedua tanpa dock (tidak ada `permission.asked`).
- Stop di tengah shell yang berjalan → `tool.failed → step.failed → execution.interrupted`, part `aborted`.
- Susulan saat sibuk (steer) → `inbox.enqueued` lalu `delivered` setelah turn; jawaban "after-busy".
- omp dimatikan di tengah turn: SIGTERM → omp membatalkan turn sendiri dan tetap hidup (`interrupted`); SIGKILL →
  `execution.failed` "omp stopped (its output closed)", part `aborted`, status `failed` (plugin: Sign in/Authenticate
  menyalakan ulang, sama dengan Devin).
- PATH tanpa omp → status `failed` "could not start omp acp …" → `absent` di plugin (diam, tidak terdaftar).
- Waktu: `session/new` 0,1–0,6 s, `session/load` 0,56 s (rekaman); buka session dari jembatan baru 56 ms. Jauh di bawah 12 s / 25 s.

**Tidak diuji:** `pwsh scripts/web.ps1 -Check` (pwsh tidak terpasang); total `scripts/clippy.sh` (hanya path yang disentuh);
omp dengan konfigurasi izin selain bawaan (lihat batasan nama part).

**Gerbang:** `cargo clippy -p acp-bridge --all-targets -- -D warnings` bersih; `cargo check -p session-view --examples` lolos; nol diagnostik clippy di `launch/acp_bridge.rs` dan
`plugin_host/services/process.rs`; `scripts/guardrails.sh` 11/11; build `dev-fast` lolos.

### Ditemukan saat uji

- **Race probe ↔ daftar:** daftar lengkap yang terbaca sebelum session probe ada membuang tombstone-nya, lalu jembatan berikutnya
  mendaftarkan probe sebagai session kosong di folder home. Diperbaiki dengan `Bridge::probes` (terpisah dari tombstone).
- `--session-dir` omp tidak mengisolasi `session/list`/`session/load` (kontrak §13): uji replay memakai penyimpanan omp biasa.
  Semua session uji (proyek scratch dan probe di `~/.omp/agent/sessions/-`) dihapus sesudahnya.

### Batasan dan masalah terbuka

- omp tidak mengirim judul lewat ACP: session omp tampil "Untitled session" (Devin mengirim `session_info_update.title`).
- Tanpa MCP (D6); sign-in hanya di terminal omp; session omp tidak bisa dihapus dari app (D2: 501 + toast); tidak ada penanda
  session terbuka di TUI omp; mode `always-ask` omp tidak didukung.
- Biaya (`usage_update.cost`, kumulatif USD) dan ukuran konteks omp (`size` 1 000 000) belum dipakai: biaya 0, konteks 262 144.
- Satu session probe kosong tertinggal di riwayat omp pengguna (folder home) pada start pertama tanpa katalog.
- Steering asli omp (`_meta.steering`) belum dipakai: susulan saat sibuk tetap menunggu turn selesai.
- Waktu pesan replay omp sintetis (omp tidak menyimpan waktu di replay): semuanya beberapa milidetik setelah pembuatan session.
- Nama part ditentukan saat call pertama kali dilihat. Untuk omp itu request izin (tanpa `name`), jadi nama berasal dari `kind`:
  bawaan omp (shell, pindah/hapus di dalam edit) benar; bila konfigurasi omp membuat `write` atau tool lain meminta izin, part
  bisa bernama `edit`/`other`. Perbaikan penuh: state call "diketahui dari request" sebelum part ditulis.
- **Ditunda (plan O14, O15):** ekor stderr agent tetap dibuang (stderr Devin adalah log tracing yang bisa memuat perintah dan path,
  keputusan Fase 1); `/acp/status` tetap mengirim teks, dan plugin mengenali agent tak terpasang dari teks jembatan sendiri
  ("could not start"). Kode alasan bertipe ditunda sampai ada pesan status yang ditampilkan ke pengguna.
- Session kosong omp (`_meta.messageCount: 0`) tidak disaring: riwayat omp nyata memuat session `messageCount: 0` berukuran
  besar, jadi saringan itu bisa menyembunyikan percakapan. Probe disembunyikan lewat `probes`; probe yang timeout (id tak
  diketahui) atau peta yang hilang membuatnya muncul sebagai session kosong.

### Perbaikan setelah review omp — 4 Des 2026

| Temuan | Perbaikan |
|---|---|
| M1 laporan | Uji tambahan di atas; O14/O15 dan yang tidak diuji ditulis eksplisit |
| m2 call hantu | Call dibuat dari request izin hanya bila request mendeskripsikannya (`title`/`kind`/`rawInput`) |
| m3 replay Devin | `Replay::since` jadi dasar terpisah, hanya untuk update tanpa waktu; update bertanda waktu (Devin) tidak bergeser |
| m4 exit | `failed` + kode keluar → selesai hanya untuk kind `execute` |
| m5 probe | Probe disimpan langsung (`save_map_now`); saringan `messageCount` tidak dipakai (lihat batasan) |
| m6 error panjang | `data.details` dipotong 2 KB |
| m7 UUIDv7 | Bentuk 8-4-4-4-12, versi 7, varian 10xx, waktu ≤ sekarang + 1 hari |
| Nit | Kontrak O13 (`probes`, bukan tombstone); komentar `agents.js`, `ALWAYS`, biaya; `refused` mengabaikan id kosong; kutipan file resmi yang tak terverifikasi dihapus |

## Fase Pi — agent ACP ketiga lewat `pi-acp` — 4 Des 2026

- **Status:** selesai dan direview (Mythos 5.2 High: approve with changes; perbaikan di bagian akhir). Branch `feat/acp-pi` (worktree terpisah) dari `dev` `ef8301abc` (Devin + omp).
  Plan rev 2 (di luar repo) direview Mythos 5.2 High (rev 1: rework; rev 2 memasukkan semua temuan). Keputusan D1–D8 ikut
  rekomendasi: D1 `pi-acp` dari PATH (`npm i -g pi-acp`, tidak terpasang → `absent`, macOS/Linux); D2 kuota pi untuk uji dengan
  model termurah; D3 keterangan netral; D4 startup info disaring; D5 satu session aktif, turn lain diakhiri dengan pesan; D6 tanpa
  kredensial = kegagalan biasa + petunjuk; D7 daftar penuh pertama, penyegaran per folder; D8 `select` ekstensi → dibatalkan.
- **Kontrak:** `docs/acp-contract.md` §14 (P1–P15), dari rekaman pi-acp 0.0.35 + kode sumbernya.

### Yang dibangun

| Bagian | Isi |
|---|---|
| Nama agent (P1) | `--acp-bridge --name <id>` (huruf kecil, angka, `-`; hanya sebelum `--`): id provider/agent di API dan folder data. Plugin mengirim `--name <id> --title <nama>` untuk semua agent (Devin, omp tidak berubah) |
| Satu session aktif (P11, D5) | `--one-session` → `Config::one_session`; `single.rs`: sebelum `session/new`/`session/load`, turn yang berjalan di session lain dibatalkan di agent (`session/cancel`), antreannya menunggu pengguna (gate seperti Stop), lalu turn berakhir `failed` "Pi runs one session at a time: opening another session stopped this one" (`interrupted` bila sedang di-Stop; prompt-nya ditinggalkan, `Rpc::abandon`). Link tidak diubah: prompt berikutnya di session itu dihidupkan lagi oleh pi-acp (`restoreSession`) tanpa menghentikan session lain |
| Pembukaan satu per satu (D7, P13) | `opening_blocked`/`pump_opens`: agent satu-session membuka satu hal sekaligus — daftar pertama (utuh, sebelum session apa pun dibuka), probe katalog, create, load; `CatalogState::Unprobed` bila probe gagal (tidak dicoba lagi) |
| Tanpa kredensial (P2, D6) | `auth_needed()` tidak memindah agent tanpa metode sign-in yang bisa dijalankan ke `AuthRequired`; `agent_error()` menambah "(sign in to Pi in a terminal, then try again)"; create yang gagal menjawab dengan pesan agent (`create_failed_reply`), bukan hanya "could not create the session" |
| Thinking tanpa mode (P6) | `/api/agent` memberi agent cadangan (`pi`) bila katalog tanpa mode; `current_mode_update` diabaikan bila katalog tanpa mode (`follows_modes`) |
| Tool pi (P7) | Nama tool dari judul satu kata (`read`/`edit`/`write`; bukan untuk kind `execute`); perintah dari `title` bila tanpa `rawInput`; output dari `_meta.terminal_output.data` (bertahap, batas 256 KB); snippet dari `edits` tunggal |
| Startup info (P9, D4) | Teks `_meta.piAcp.startupInfo` dari jawaban `session/new` disimpan (`Bridge::preludes`); chunk pertama yang sama persis dibuang |
| Daftar (P12, D7) | `list.rs`: `Refreshing { cwd, rest }`; penyegaran agent satu-session membaca tiap folder session yang dikenal; tombstone hanya dibuang setelah baca pertama |
| Pilihan ekstensi (P5, D8) | Request izin tanpa opsi menolak (pi-acp `select`: semua opsi `allow_once`) dijawab `cancelled` tanpa dock (`permission.rs`); `confirm` (ya/tidak) lewat dock biasa |
| Plugin | `agents.js` + `{ id: "pi", command: ["pi-acp"], oneSession: true }`; 63 locale (`agent.pi` "Pi", `row.detail.pi`) |

### Verifikasi

**Rekaman (B1, `HOME` scratch):** `~/.pi/agent/sessions` pengguna 12 file sebelum dan sesudah semua uji; checksum
`~/.pi/pi-acp/session-map.json` dan `settings.json` sama.

**Jembatan + pi asli (HTTP, `HOME` scratch, pi-acp dari prefix scratch):**
- `/acp/status` `ready`, `signIn:false`; `/api/agent` `["Pi"]`; 16 model; `POST …/model` (haiku) → 204.
- Prompt baca + edit + tulis + bash `exit 3`: `read`, `edit {path, oldString, newString}` (diff utuh), `write {path, content}`,
  `shell {command: "echo ok && sh -c 'exit 3'"}` `completed`, output "ok … Command exited with code 3", `exit: 1` (P7); reasoning
  tampil; startup info tidak masuk balasan.
- D5: turn A (`sleep 15`) + pesan susulan di A → buat session B (1,1 s) → A `execution.failed` "Pi runs one session at a time: …"
  seketika, tidak ada eksekusi A lagi selama 6 s (susulan menunggu); prompt berikutnya di A dihidupkan lagi tanpa load dan dijawab
  (susulan ikut); prompt di B sesudahnya juga dijawab; hapus B → 204.
- Start pertama: `/api/model` 2,3 s dengan 16 model (probe setelah daftar pertama), bukan 8 s.
- PATH tanpa pi-acp → status `failed` "could not start pi-acp …" (plugin: `absent`); pi-acp tanpa pi → create 503 "Pi could not
  create the session: Internal error: Could not start pi: executable not found …".
- Tanpa kredensial (`HOME` kosong): create 503 "Pi could not create the session: Authentication required: Configure an API key or
  log in with an OAuth provider. (sign in to Pi in a terminal, then try again)"; status tetap `ready`.
- Proses yatim: rantai `node pi-acp → pi → bash → sleep 40`; keluar lewat stdin (46 ms), `kill -9` jembatan, `kill -9` pi-acp
  (status `failed` "Pi stopped (its output closed)") → **tidak ada** proses tersisa setelah 5 s.

**App ujung ke ujung (Drive, `HOME` scratch):** Home menampilkan Devin dan **Pi** (badge ACP), Settings › Servers tiga baris ("Pi
over the Agent Client Protocol"); omp tak terpasang di PATH uji → diam; Add project di Pi → session → "Ran 1 command", jawaban
"done-pi", judul dari prompt pertama, composer `Pi · Pi / anthropic/Claude Opus 5.5 · Medium`; quit → tidak ada proses tersisa.

**Regresi:** Devin (jembatan): 244 model, "pong", hapus 204. omp (jembatan): dock shell, diff, `exit 3`, penolakan, hapus 501, Stop.

**Gerbang:** `cargo clippy -p acp-bridge --all-targets -- -D warnings` bersih; nol diagnostik clippy di `launch/acp_bridge.rs` dan
`plugin_host/services/process.rs`; `cargo check -p session-view --examples` lolos; `scripts/guardrails.sh` 11/11; build `dev-fast`.

**Tidak diuji:** `web.ps1 -Check` (pwsh tidak terpasang); ekstensi pi yang meminta izin (`confirm`/`select`); Windows.

### Batasan

- Tool bawaan pi tidak meminta izin: tidak ada dock (pi = tanpa persetujuan).
- Satu session Pi aktif: membuka atau membuat session Pi lain menghentikan turn yang berjalan (dengan pesan) dan menahan antreannya
  sampai pengguna mengirim pesan berikutnya di sana.
- Output perintah panjang bisa berulang (pi-acp mengirim ulang seluruh teks bila pi memotongnya).
- Replay menggabungkan dua pesan user berurutan (tanpa `messageId`).
- Kode keluar perintah yang gagal selalu 1 (pi-acp); kode asli ada di teks output.
- Error pi (kuota, token) tampil sebagai balasan biasa yang "berhasil" (pi-acp memetakan error ke `end_turn`).
- Replay session lama: baris bash tanpa perintah ("bash"), edit tanpa path, tanpa waktu asli.
- `select` dari ekstensi pi (daftar pilihan) dibatalkan: ekstensi yang membutuhkannya tidak bisa dipakai lewat app.
- Tanpa MCP; login hanya di terminal (`pi`); prompt berawalan `/` dicegat pi-acp; Windows tidak didukung.
- Daftar: session yang dibuat di CLI pi pada folder yang belum dikenal app muncul setelah app dibuka ulang.

### Perbaikan setelah review Pi — 4 Des 2026

| Temuan | Perbaikan |
|---|---|
| M1 susulan sebelum `new` | Turn lain: `session/cancel`, gate seperti Stop (antrean menunggu), baru `Ended`; link tidak diturunkan (restore pi-acp) |
| M2 pembukaan bersamaan, daftar pertama | Slot pembukaan (`opening_blocked`, `pump_opens`): daftar pertama → probe → create → load, satu per satu |
| M3 tunggu katalog 8 s | Probe saat gilirannya (setelah daftar pertama); `Unprobed` bila gagal, katalog dijawab langsung |
| m1 turn yang di-Stop | `Interrupted`, bukan gagal |
| m2 restore | Desain D5 memakai restore; kontrak P11 diperbarui |
| m3 D8 terlalu lebar | Hanya ≥ 2 opsi yang semuanya `allow_once` |
| m4 baris hantu `confirm` | Call kind `other` tidak dibuat dari request izin |
| m5 output | `terminal_output` hanya dikumpulkan untuk call ber-`content` terminal; pengulangan dicatat sebagai batasan |
| m6 folder penyegaran | Ditambah bentuk kanonik dan semua proyek yang dikenal |
| m7 `preludes` | Dibuang saat session dilupakan |
| m8 gerbang/uji | PATH tanpa pi-acp, pi-acp tanpa pi, proses yatim: diuji (di atas) |
| Nit | `--name` tidak valid → keluar 2 dengan pesan; komentar `app.js` |

## Fase 5 — Terminal session (4 Des 2026, branch `feat/acp-terminal`)

**Isi:**
- Tab Terminal di session Devin, lewat `crates/acp-bridge/src/term.rs` (daftar terminal, PTY, rute HTTP, tiket) dan `term_ws.rs` (WebSocket).
- `http.rs` melayani rute terminal di thread koneksi, dan socket diautentikasi oleh tiket.
- Session yang dihapus mengakhiri terminalnya (`admin.rs forget`), dan `shutdown` mengakhiri semuanya.
- `/api/info` mengiklankan `persistentPty`.
- Kontrak ada di `docs/acp-contract.md` §15.

**Verifikasi:**
- `cargo clippy -p acp-bridge --all-targets -D warnings` bersih, `scripts/guardrails.sh` 11/11, build `dev-fast` berhasil.
- **Uji protokol** (klien Bun meniru app) lolos:
  - kapabilitas;
  - buat (cwd, ukuran, `/bin/zsh`) dan daftar;
  - `attached` sebagai controller dengan `inputProtocol` 1, lalu `replay_complete`;
  - echo, dan resize → `resized` dengan `stty size` 40×120;
  - observer menerima replay dan inputnya dibuang;
  - tiket kedua kali atau tanpa tiket → ditolak;
  - ganti nama (`title_changed`) dan kembali ke judul awal;
  - snapshot dengan `head 0`;
  - takeover → `controller_changed`;
  - `exit 3` → `exited` (3) dan close 1000 ke kedua socket, status `exited`, sambungan baru ke terminal itu → 4404;
  - DELETE → 204, socket 4404, shell mati, snapshot 404;
  - HTTP tanpa auth → 401;
  - jembatan keluar → shell mati.
- **Uji UI** (Drive, app sungguhan): session Devin → ⌃\` membuka "Terminal 1" → `echo hi-$((6*7)); stty size; pwd` menampilkan `hi-42`, `39 96` (mengikuti panel) dan folder proyek. Saat app ditutup, `zsh -l` ikut mati.
- 3 session uji Devin dihapus (filter cwd scratchpad sesi ini saja), sehingga riwayat kembali berisi 50 session.

**Batasan yang diketahui:**
- Terminal tidak bertahan setelah app di-restart, karena jembatan hidup bersama app.
- Tanpa emulator VT, judul dari shell (OSC) tidak dibaca; tab memakai "Terminal N" atau nama dari pengguna.
- Checkpoint saat resize atau buffer terpotong berupa output mentah, jadi bisa terlihat sedikit berbeda sampai shell menggambar ulang.

### Review Fase 5 dan perbaikannya (4 Des 2026)

Review independen menemukan 4 masalah High, 6 Medium dan 11 Low. Semua kecuali satu diperbaiki di `term.rs` dan `term_ws.rs`, yang kini disusun ulang:

- **H1 (terminal yang keluar tidak pernah dibuang):** shell yang keluar kini dibuang dari daftar (`forget`) dan PTY-nya dilepas. App memang menutup tab tanpa DELETE; token atau snapshot berikutnya mendapat 404, yang dibaca klien sebagai "exited".
- **H2 dan M4 (kueri terminal tak dijawab):** `answers` menjawab DA1 (`CSI c`), DSR (`CSI 5n`), dan di Windows CPR (`CSI 6n`, yang ditanyakan ConPTY saat mulai karena `INHERIT_CURSOR`). Kueri yang terpotong di antara dua kali baca tetap terlihat (`carry`).
- **H3 (handle PTY tak pernah dilepas):** handle PTY (`Pty`) kini hanya ada di `Life::Running`. Saat keluar atau berakhir, handle dilepas (`Effect::Release`). Thread pembaca dan penunggu hanya memegang `Weak`, sehingga ConPTY tertutup dan pembacanya berhenti.
- **H4 (tanpa backpressure, Ctrl+C tertahan):** output kini memakai model pull. Output disimpan di `VecDeque`, tiap socket mengirim dari posisinya sendiri saat di-*poke* (paling banyak satu poke tertunda per socket), dan socket yang tertinggal mendapat reset `resized` dengan checkpoint. Input klien didekode di thread pembaca socket, sehingga tidak antre di belakang output.
- **M1 (checkpoint mulai di tengah escape sequence):** checkpoint kini selalu disejajarkan ke batas baris saat ada byte yang hilang.
- **M2 (pemangkasan output mahal):** `VecDeque` memangkas dari depan tanpa memindahkan 4 MB.
- **M3 (socket menghabiskan slot HTTP):** socket mengembalikan slot HTTP saat upgrade dan punya batas sendiri, `MAX_SOCKETS` 48. Batas terminal kini 32.
- **M5 (bukan state machine eksplisit):** `Life {Running{pty, control, attachments}, Exited{code}}` dengan satu `step(&mut State, given, Event) -> Vec<Effect>`. `Control {Nobody, Held}` dan `Title {Given, User}` menggantikan field ganda. Efeknya (Tell/Close/Resize/Input/Release) dijalankan di luar lock.
- **M6 (input hilang saat tak ada pengendali):** saat tidak ada pengendali, frame pertama dari non-observer mengambil kendali.
- **Low:**
  - L1: rahasia dihapus dari env shell (`agent::SECRETS`);
  - L2: tiket dari `getrandom`;
  - L3: resize di luar lock, dan sisi grid dibatasi ≤ 1000;
  - L5: child dimatikan saat spawn gagal;
  - L6: `EINTR` diulang;
  - L7: batas terminal dicek dan dimasukkan di bawah satu lock;
  - L8: `Gate::Closed` setelah `end_all`;
  - L9: `GET /api/config/shell` (Windows: pwsh, powershell, Git Bash, cmd; selain itu `$SHELL`), dipakai juga sebagai shell default;
  - L10: socket dikunci dengan serial jembatan;
  - L11: tertangani oleh reset `Behind`.
- **Tidak diubah, L4:** pembunuhan di Unix hanya memakai SIGHUP dari portable-pty. Setelah H3, master ditutup saat berakhir, sehingga shell tetap menerima SIGHUP. Program yang sengaja mengabaikan HUP (`nohup`) dibiarkan hidup, seperti di terminal biasa.

**Verifikasi ulang:**
- clippy `acp-bridge` bersih dan guardrails 11/11.
- Uji protokol: semua yang sebelumnya lolos tetap lolos, ditambah:
  - terminal yang sudah keluar hilang dari daftar (token dan snapshot 404);
  - DA1 dijawab (`da-len=8`);
  - banjir `cat /dev/urandom | base64` (8 MB dalam 1,5 detik) lalu Ctrl+C: prompt kembali dalam **53 ms**, RSS jembatan 31 MB;
  - 5 kali attach ulang berturut-turut;
  - `/api/config/shell` → `[{zsh, /bin/zsh}]`.
- Uji UI ulang: terminal berjalan, lalu `exit` menutup tabnya.
- Windows (H2, ConPTY) belum diuji di mesin Windows.

## Nama tool Devin dan mode izin (4 Des 2026, branch `fix/acp-tool-names`)

Temuan saat pengguna mencoba app:

**1. Skill tampil sebagai "Skill" tanpa nama.**
- **Penyebab:** tool `skill` Devin membawa `{skill}` atau `{command:"invoke"|"search"|"list", …}`, sedangkan app membaca `input.name` (`crates/session-view/src/tools/lists.rs:253`).
- **Perbaikan di `tools.rs describe`:**
  - `invoke`/`{skill}` → `skill {name}` ("Loaded megaplan skill");
  - `search` → `grep {pattern: kata kunci}`;
  - `list` → baris generik `skills`.
- **Tool lain ikut dipetakan:**
  - `find_file_by_name` → `glob`
  - `web_search` → `websearch`
  - `code_search` → `grep`
  - `view_image` → `read`
  - `mcp_call_tool` → `<server>_<tool>` (hanya kalau server diketahui; saat replay Devin hanya mengirim argumen dalam).
- **Bentuk argumen:** diambil dari riwayat Devin pengguna (`~/.local/share/devin/cli/sessions.db`, hanya baca).

**2. Mode izin tidak terlihat.**
- **Penyebab:** pemilih mode Devin sudah ada (pemilih agent), tapi:
  - session yang dibuka ulang setelah restart dan riwayat hasil replay bertanda `agent: "devin"` dan model `devin`, sehingga composer menampilkan "Devin / Devin";
  - label dibuat app dari id agent dengan huruf pertama dikapitalkan (`crates/session-view/src/pickers/host.rs:178`), sehingga muncul "Bypass-permissions".
- **Perbaikan di `config.rs`, `bridge.rs`, `load.rs`:**
  - Mode Devin ditampilkan sebagai mode izin (pilihan pengguna, mengikuti menu Claude Code). Id baru: `accept edits` (Code), `auto` (Smart), `ask`, `plan`, `bypass permissions`. Id lama (`code`, …) tetap dikenali. Devin tidak punya mode yang selalu bertanya, jadi tidak ada "Manual".
  - Pilihan per session (model, thinking, speed, mode) disimpan di peta (`picks`) dan dibaca lagi saat boot.
  - Yang belum diketahui jatuh ke default Devin, bukan ke nama agent.
  - Pesan replay diberi mode dan model dari jawaban `session/load` (di `LinkEffect::Ready`).

**Verifikasi:**
- clippy `acp-bridge` bersih.
- Dua session lama asli dimuat lewat jembatan terisolasi:
  - nama skill terbaca ("hyperframes", "browser-harness");
  - pencarian skill tampil sebagai pencarian;
  - agent dan model pesan sesuai session (`bypass permissions`, `swe-2-high`), bukan `devin`.
- **UI (Drive):** session yang dibuka ulang menampilkan "Accept edits ✓", menunya Accept edits / Auto / Ask / Plan / Bypass permissions, dan modelnya Fusion.
- **Ganti mode** auto → plan → bypass permissions dikonfirmasi Devin, dan id lama `code` → accept edits.


## Delegasi ke agent ACP lewat MCP — Fase 0 dan 1 (5 Des 2026, branch `feat/acp-delegate`)

Rencana: `docs/acp-delegate-plan.md` (rev 3, disetujui). Jawaban spike dan kontrak: `docs/acp-contract.md` §16.

**Fase 0 (spike), ringkas:**
- Claude Code, agent OpenCode biasa dan Claude Agent (dengan MCP di `opencode.json`) semuanya menyelesaikan panggilan tool 70 dan 330 detik; tidak ada batas yang ketemu. Claude Agent **tidak** membaca `.mcp.json` proyek milik Claude Code, hanya `opencode.json`.
- Mode hanya-baca belum terbukti ditegakkan harness: Devin `plan`/`ask` menolak mencoba menulis (perilaku), omp `plan` memblokir tool tulis tapi shell hanya jadi permintaan izin. Worktree sekali pakai dan `reviewer_modified` (Fase 2) tetap perlu.
- Session delegasi di folder yang belum jadi proyek di app tampil di daftar session server di Home, bukan sebagai proyek di sidebar.
- Windows hanya dipikirkan (tidak ada mesin Windows): lihat kontrak §16.1 (d).

**Fase 1 (jembatan dan inti MCP):**
- **Jembatan (`crates/acp-bridge`):**
  - `endpoint.rs` (baru): token delegasi 128 bit, daftar rute yang boleh dipakainya, dan `endpoint.json` (atomik, 0600, ditarik saat `quit`).
  - `http.rs`: `Guard` menerima password (lingkup penuh) atau token (lingkup delegasi); lingkup dicek sebelum rute berkas dan terminal; `Request.scope`.
  - `delegate.rs` (baru): `POST /acp/delegate/mark`, `GET /acp/delegate/:sid`, dan penolakan 403 bagi token yang mencoba prompt/interrupt/pilih pada session yang belum ditandai.
  - `Meta.delegated` dan `Meta::titled`: judul `⇢ …` bertahan terhadap penggantian nama dari agent dan penyegaran daftar; tersimpan di peta.
  - `/api/info.acp` memuat `one_session` dan `delegate_api`.
- **Crate baru `crates/acp-mcp`** (`forbid(unsafe_code)`, pakai `ureq`, tiap file < 450 baris): `mcp` (stdio, event loop, konkurensi, cancel, progres; state machine koneksi), `discover` (penemuan; state machine `Unknown/Found/Stale`), `events` (pemantau SSE per jembatan; state machine `Connecting/Live/Backoff`), `delegate` (state machine `Validating → … → Watching`), `status`, `session`, `git`, `roles` (hanya baca, validasi, pembatasan dari berkas proyek), `catalog`, `tools`, `schema`, `ids`, `client`. Tool: `list_agents`, `roles`, `delegate`, `wait` (banyak session), `result`, `stop`.
- **App:** `launch/acp_mcp.rs` (cabang `--acp-mcp`, `--data-dir`, `ACP_MCP_WAIT_SECONDS`, `ACP_MCP_ROLES`), dipanggil dari `run_native` tepat sesudah `--acp-bridge`. `launch/mod.rs` tetap 799 baris (dua `pub use` Windows digabung menjadi satu, satu atribut ganda dibuang).
- **Skrip dev:** `scripts/acp-mcp-client.ts` (Bun, tanpa asersi): memulai server, memanggil tool yang disebut berurutan, mencetak jawabannya.

**Verifikasi** (app Drive terisolasi `RUNE_DIRS_ROOT`, proyek git di scratch, Devin model default, `--acp-mcp` dengan `RUNE_DIRS_ROOT` yang sama):
- `list_agents`: tiga agent (Devin 122 model, omp 30, Pi 16) dengan mode dan default; `roles` memvalidasi tiga peran bawaan.
- **Done criteria Fase 1:**
  - delegasi Devin (`bypass permissions`, buat `hello.txt`) → session `⇢` tampil di Home app dan dibuka dari sana → `idle` dengan jawaban "I created `hello.txt` containing exactly `hi`." dan `changed_files: [hello.txt added]` + diff dari git;
  - dengan `accept edits`, izin shell tampil di dock app dan terlapor `needs_permission` (`{tool: shell, summary}`); disetujui lewat klik "Allow once" di UI → `wait` kembali `running`, lalu hasil dari git;
  - pilihan salah (model, mode, role+agent, folder relatif, worktree `new`) ditolak dengan pesan jelas tanpa membuat session; pilihan yang jembatan buang diam-diam (effort `turbo`) tertangkap verifikasi (`strict` → tidak ada prompt; `strict:false` → `warnings`); omp dengan model, effort, mode semuanya terverifikasi di `effective`;
  - tanpa app (folder kosong, endpoint basi, token salah): pesan menyebut folder yang dicari dan build lain yang punya jembatan;
  - token delegasi: 403 untuk `fs/read`, `fs/list`, terminal, balasan izin, `DELETE`, `PATCH`; 401 untuk token salah/kosong.
- Tambahan: dua delegasi paralel + `wait` banyak session (kembali saat satu selesai); `stop` di tengah turn saat `wait` terbuka (keduanya kembali `stopped`); progres dan cancel; Pi sibuk ditolak tanpa `force`; jembatan di-`kill -9` → plugin menyalakan ulang dan proses MCP yang sama menemukannya lagi; SIGTERM ke app → `endpoint.json` hilang; MCP baru menyambung ke session lama lewat `GET /acp/delegate/:sid`.
- `cargo clippy -p acp-bridge -p acp-mcp --all-targets -- -D warnings` bersih; `scripts/guardrails.sh` → 11/11.
- Dibersihkan: sesi Devin uji (hanya yang `cwd`-nya di scratch sesi ini, lewat `session/delete`) dan sesi `opencode run` uji (`spike-*`, `--archived`). Sesi omp dan Pi uji tidak bisa dihapus lewat ACP (omp tidak punya `session/delete`) dan tetap di penyimpanan masing-masing, `cwd`-nya di folder scratch.

**Belum diverifikasi:** Windows; Claude Code/OpenCode sebagai orchestrator **lewat skill** (Fase 3); `follow_up`, `review`, `worktree_remove`, worktree `new`, `stalled`, rekonstruksi penuh (Fase 2); pendaftaran MCP di konfigurasi nyata (Fase 3, menunggu izin); model Devin non-default (kuota).

**Penyimpangan dari rencana:**
- `mark` dipindah ke sesudah `Create` (sebelum pilihan diverifikasi), dan token delegasi hanya boleh men-drive session yang ditandai; `mark` hanya untuk session tanpa percakapan.
- `delegate_api` (bilangan bulat) di `endpoint.json` dan `/api/info` untuk cek versi, selain `bridge_version`.
- `GET /acp/delegate/:sid` menyimpan `record` (titik dasar, id prompt, peran) di jembatan, sehingga MCP yang di-restart tetap bisa `wait`/`result`.
- Rute tambahan di lingkup: `GET api/session` (daftar) dan `GET …/diff`.
- Effort tidak divalidasi terhadap katalog sebelum dikirim (daftar jembatan satu untuk semua model); verifikasi sesudah pilihan yang memutuskan.
- `list_agents` memadatkan: `@fast` jadi flag `fast` pada model, dan `efforts` disebut sekali bila sama untuk semua model.
- Berlaku untuk roles bawaan: tanpa berkas peran, tiga peran bawaan (D6) dipakai (`source: built-in`); `implementer` bawaan berworktree `new` sehingga di Fase 1 butuh `worktree: "current"` atau agent eksplisit.
- `max_parallel` dihitung dari delegasi proses MCP itu sendiri (bukan semua yang ada di jembatan).


## Delegasi lewat MCP — perbaikan review dan Fase 2 (5 Des 2026, branch `feat/acp-delegate`)

Rincian kontrak: `docs/acp-contract.md` §16.2 (token, plafon), §16.6 (perbaikan review), §16.7 (Fase 2).

**A. Guardrails.** `net-trust` gagal di `acp-mcp` (laporan Fase 1 yang menulis 11/11 keliru). Perbaikan: dependensi `net-trust`, `net_trust::agent_config_for("http://127.0.0.1:<port>")`, `max_redirects(0)`. `scripts/guardrails.sh` dijalankan ulang di akhir dengan PATH rustup: lihat Verifikasi.

**B. Temuan review (Mythos 5.2) menjadi:**

| Temuan | Jadi |
|---|---|
| H1 plafon mode | `policy.rs` + `delegate-policy.json` dibaca tiap permintaan; dipaksakan di jembatan pada create/agent/model/prompt untuk token; MCP memvalidasi mode eksplisit dan mode peran; `list_agents` hanya menampilkan mode yang diizinkan; Pi ditolak kecuali `allow_modeless` |
| H2 pembacaan token | `vcs/*`, daftar session, `message/:mid` dicabut; `capabilities` hanya untuk lingkup penuh; `delegate_refusal` meluas ke semua GET per-session dan `acp/delegate/:sid`; SSE token = `{type, sessionID}` hanya untuk session yang di-mark |
| M1 rekor mark | batas 64 KB, hash 12 heks; galat menyebut id session |
| M2 selesai | hasil dari akhir pesan asisten bila turn diikuti prompt (tanpa `idle`); membaca halaman `cursor.next` |
| M3 SSE terputus 45 d | `timeout_per_read` |
| M4 yatim | cek cancel sebelum prompt; id session di semua galat; timeout dipotong ke sisa waktu |
| M5 git | `deleted`, `reverted`, catatan pemotongan, `--no-renames`, tanpa `split_at`, `GIT_LITERAL_PATHSPECS` |
| M6 | state `unreachable` |
| M7 | satu-session gagal-tertutup |
| M8 | slot `max_parallel` di bawah mutex (daftar dari jembatan); berkas peran proyek sampai puncak repo; `enabled:false` berlaku untuk `agent` eksplisit |
| M9 | token hanya me-`mark` session buatannya (`Meta.delegable`) |
| Low | `Guard.delegate: Option`; berkas tmp `create_new`; `Phase` membawa data; `CallState`; tanpa `Instant::now()` di `step`; `Stale` tanpa `since`; batch → -32600, pra-`initialize` → -32002, non-UTF-8, thread gagal tetap dijawab; retry 503 via `Failure::Http`; `Timeout` terpisah; satu agent ureq per jembatan; `find` memakai sesi yang diketahui; jalur relatif dijadikan absolut. `launch/mod.rs` tetap 799 baris (file itu tidak disentuh) |

**C. Fase 2:** `follow_up` (+`queued`), `needs_permission` + `waiting_since`, `stalled`, progres, rekonstruksi, `worktree: new`, `worktree_remove`, sandbox di jembatan, `review` (+`reviewer_modified`), Pi + `force`.

**Verifikasi** (app Drive terisolasi `RUNE_DIRS_ROOT`, jembatan mandiri dengan password diketahui untuk pemeriksaan token, Devin model default, repo git kecil di scratch):
- Token: sesi pengguna (tanpa mark) 403 untuk semua GET/POST; `vcs*`, daftar session, `message/:mid`, `project`, `fs`, terminal, izin, DELETE, PATCH 403; mode di atas plafon 403 (juga id mentah `smart`/`bypass`) saat buat, ganti, dan prompt setelah pengguna menaikkan mode; mark session pengguna 403; SSE token tanpa muatan.
- Fase 1 diulang: `list_agents` (mode yang diizinkan), `roles`, penolakan mode/Pi di MCP, omp dengan model/effort/mode terverifikasi.
- Fase 2 (kriteria §6): izin tertunda terlapor dengan isi, disetujui di dock lewat Drive, `wait` kembali `idle`; `follow_up` → `queued` → jawaban "second"; `stalled` dan rekonstruksi dari proses MCP baru; dua implementer paralel di worktree masing-masing (tiga serentak → satu ditolak oleh `max_parallel`), tree utama tidak tersentuh; `worktree_remove` menolak kotor/belum merge/di luar dan menghapus setelah merge; sandbox di `/api/project`, `/api/worktree`, `/api/location`; `review` omp (Opus 5.5, `plan`) tanpa mengubah tree, dan `reviewer_modified: true` terdeteksi pada reviewer yang sengaja diminta menulis; Pi dengan `allow_modeless`, ditolak saat sibuk, `force` menghentikan turn lain.
- Dibersihkan: sesi Devin uji (hanya `cwd` di scratch, lewat `session/delete`). Sesi omp dan Pi uji tidak bisa dihapus lewat ACP.

**Belum diverifikasi:** Windows; pengelompokan sandbox **di UI** (hanya jawaban jembatan yang diukur, Drive tidak membuka pohon proyek ACP); Claude Code/OpenCode sebagai orchestrator lewat skill dan pendaftaran MCP (Fase 3, menunggu izin pengguna); model Devin non-default; `review` untuk tree yang sangat besar (diff dipotong 120 KB).

**Risiko / catatan:**
- Agent tidak meng-commit sendiri di worktree; orchestrator harus meng-commit (atau tugas menyuruh) sebelum merge, dan `worktree_remove` menolak selama kotor.
- Mode bukan penjaga (reviewer omp `default` menulis ke repo asli saat diminta); `reviewer_modified` hanya melapor, tidak mencegah.
- Satu eksekusi Devin `accept edits` pernah berakhir "model ended its turn without a response" setelah izin disetujui (Fase 1), tidak terulang di Fase 2.
- Slot `max_parallel` dihitung dari session yang berjalan di jembatan; delegasi yang prompt-nya masih menunggu sinkronisasi pilihan bisa terlewat sesaat.

## Delegasi Fase 3 (5 Des 2026, branch `feat/acp-delegate`)

Pengguna mengizinkan tiga hal: pasang app baru, daftarkan MCP di `opencode.json`, dan tulis skill orchestrator. Tidak dikerjakan: pendaftaran di Claude Code (tidak diminta) dan halaman Settings "Agent roles" (tidak diminta).

**App:** build `feat/acp-delegate` terpasang di `~/Applications` lewat `bundle.sh` dengan `MAC_APP_FLAGS=--no-rune-ready`. Pemasangan biasa gagal di tanda "siap" seperti sebelumnya. Ketiga jembatan (Devin, omp, Pi) menulis `endpoint.json`.

**Pendaftaran:** `~/.config/opencode/opencode.json` diberi `mcp.agents = {type: "local", command: ["<app>/Contents/MacOS/opencode-desktop", "--acp-mcp"], enabled: true}`. Cadangannya `opencode.json.bak-before-agents-mcp`, dan entri lain tidak diubah. Server OpenCode langsung memuatnya, sehingga sembilan tool `agents_*` tersedia di session OpenCode. `opencode mcp list` dari CLI Bun melaporkan "No MCP servers configured", jadi CLI itu membaca konfigurasi dengan cara lain dan tidak menjadi acuan.

**Skill:** `~/.config/opencode/skills/delegate-to-agents/SKILL.md` berisi alur orchestrator: roles, tulis task, `wait` dan cara menangani tiap status, review, `follow_up`, merge worktree, `worktree_remove`, laporan, serta aturan (izin tetap di pengguna, tidak mengedit tree pekerja, Pi satu session, kuota, tanpa rekursi). OpenCode langsung mengenalinya.

**Uji ujung ke ujung:** session OpenCode berperan sebagai orchestrator, lalu `delegate` dengan peran `explorer` (Devin, model default Fusion, mode Ask) di repo uji kecil berisi bug `add()`.
- Hasilnya `idle` dalam satu panggilan, dengan jawaban yang menunjuk baris 2 (`a - b` → `a + b`) dan `changed_files: []`.
- Session `⇢` tampil di app.
- Judul yang diberikan diganti oleh judul Devin, tapi awalan `⇢` tetap ada.

**MCP terhadap app sungguhan:** `initialize`, `tools/list` (9 tool), `list_agents` (semua model Devin), dan `roles` (tiga peran bawaan valid). Tidak ada baris stdout yang rusak.