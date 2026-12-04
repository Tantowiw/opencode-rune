# Plan: Integrasi agent ACP (Devin CLI) ke OpenCode (Rune)

Status: **rev 2 — Fase 0–3, 2.5, 4 (model/thinking/mode Devin) dan 5 (terminal session, `docs/acp-contract.md` §13) selesai (lihat `docs/acp-progress.md`)** · Branch: `feat/acp-client` · Belum ada kode yang ditulis.

## 1. Tujuan

Pengguna bisa memilih **Devin** sebagai "server" di aplikasi, lalu chat dengannya memakai timeline, composer,
dock permission, dan tampilan tool/diff yang sudah ada, persis seperti session OpenCode.

**MVP (Fase 0–3):**
- Menambah proyek (folder) lewat pemilih folder, membuat session Devin baru, kirim prompt, jawaban streaming (teks + reasoning).
- Tool call tampil di timeline dengan judul dan kartu yang benar; edit file tampil sebagai diff.
- Plan dari agent tampil sebagai daftar todo.
- Permintaan izin tool muncul di dock permission; balasan diteruskan; dock tertutup setelahnya.
- Tombol Stop membatalkan turn; pesan susulan saat Devin sibuk diantrekan.
- Daftar session Devin di sidebar dan membuka ulang session lama.
- Status login Devin terlihat; jembatan dan proses `devin` tidak tertinggal setelah app ditutup.

**Bukan target MVP:** terminal/PTY, Review changes (Fase 2.5), revert/fork/rewind, worktree, pemilih model,
build web (wasm tidak bisa menjalankan proses), share session, agent ACP selain Devin.

## 2. Keputusan arsitektur

Aplikasi **terikat erat ke HTTP**: `Server` (`crates/opencode-kit/src/client.rs:148`) tanpa trait, 56 titik
`Source::Live { server, .. }`, 33 job `jobs.job(|server| …)`, pool page-read HTTP sendiri, dan beberapa feature
memakai `Server` langsung. `runtime::sync` membuang server tanpa `http()` (`workspace/servers/runtime.rs:222`).

| Opsi | Cara | Perubahan ke kode yang ada | Risiko |
|---|---|---|---|
| A. Backend non-HTTP | `ServerConn::Acp` + adapter tripel channel `(Request, Write, Incoming)` | Besar | Tinggi; konflik berat saat sinkron upstream |
| **B. Jembatan ACP → API OpenCode (dipilih)** | Proses jembatan lokal: ACP ke `devin acp`, subset API HTTP/SSE OpenCode di `127.0.0.1` dengan password acak | **Kecil**: 3 edit di `apps/desktop` (§3) + crate dan plugin baru | Kontrak JSON harus tepat (§4, §5) |
| C. Jembatan in-process (thread di app) | Sama dengan B tetapi berjalan di proses app | Sedang (registrasi sisi Rust) | Crash jembatan menjatuhkan app; tidak dipilih |

Opsi B meniru pola plugin WSL (`plugins/wsl/app.js:420-460`): spawn proses, cek `/api/info`, daftarkan entri lewat
`ctx.AddServerSource(...)` → `ServerConn::Plugin` → `PluginStatus::Ready { http: HttpBase { url, password } }`
(`crates/opencode-servers/src/plugin_server.rs`, `workspace/servers/registry.rs:47-66`). Tidak ada cek versi:
`/api/info` cukup memuat `version` string (`servers/probe.rs:90-93`).

```
┌──────────────── OpenCode (Rune) ────────────────┐        ┌──── jembatan ACP ────┐        ┌── agent ──┐
│ timeline · composer · dock · sidebar            │  HTTP  │ subset API OpenCode  │ stdio  │ devin acp │
│ opencode-kit Server (tidak berubah)            ─┼───────►│ + SSE /api/event     ├───────►│ (JSON-RPC)│
│ plugins/acp (server source "Agents (ACP)")      │◄───────┤ penerjemah ACP→event │◄───────┤           │
└─────────────────────────────────────────────────┘        └──────────────────────┘        └───────────┘
```

## 3. Komponen dan perubahan

**Baru:**

| Tier | Path | Isi |
|---|---|---|
| 3 | `crates/acp-bridge` | Satu crate (`#![forbid(unsafe_code)]`, tanpa UI, tanpa tokio) dengan modul: `client` (spawn agent, JSON-RPC 2.0 per baris di stdio, korelasi request/response, ekor stderr 8 baris; pola proses dari `features/office/src/engine/process.rs`), `http` (server HTTP thread-per-koneksi + keep-alive, Basic auth), `sse`, `store` (session/pesan dalam bentuk JSON OpenCode, peta ID persisten di disk), `translate` (ACP → event OpenCode), `routes`. Parsing `serde_json::Value` longgar; `agent-client-protocol-schema` 1.22 hanya sebagai acuan. SDK `agent-client-protocol` (async, `futures`/`async-io`) **tidak** dipakai. Dipecah jadi `acp-client` terpisah hanya jika ada pemakai kedua. |
| 1 | `plugins/acp/` | Plugin JS (CommonJS): `AddServerSource({ id: "acp", title: "Agents (ACP)" })`, satu entri preset **Devin**; spawn jembatan dengan `Process.Spawn({ program: "opencode-desktop", args: ["--acp-bridge", …], keepStdin: true })`; baca port dari stdout; cek `/api/info`; laporkan `ready`/`auth`/`failed`; `connect(id)` untuk login (batas 120 s); baris di Settings › Servers; state machine seperti `plugins/wsl/machine.js`; lokal i18n. |

**Edit kecil di kode yang ada:**

| File | Perubahan | Alasan |
|---|---|---|
| `apps/desktop/src/plugin_host/services/process.rs` (`resolve_program`, ±:22-44) | Alias program `"opencode-desktop"` → `std::env::current_exe()` | Plugin tidak punya API path exe; tanpa ubah `contract.json` |
| `apps/desktop/src/lib.rs` (`run_native`, dekat `askpass::run_if_asked()` ±:353) | Cabang `--acp-bridge` sebelum `storage::start()` dan single-instance (±:375-383) | Jembatan tidak boleh membuka jendela/storage app; exe tipis Windows ikut lewat `run_native` |
| `apps/desktop/Cargo.toml` | Dependensi `acp-bridge` di bawah `cfg(not(target_arch = "wasm32"))` | Agar `scripts/web.ps1 -Check` tetap lolos |
| `Cargo.toml` (root) | `crates/acp-bridge` di `members` | Rule 11 arch-check |

Tidak ada feature crate di `features/`, tidak ada field `App` baru, root `.rs` di `apps/desktop/src` tetap 6/10.

## 4. Kontrak koneksi dan penerjemahan event

### 4.1 Koneksi
- **Auth:** `Authorization: Basic base64("opencode:<password>")` (`client.rs:205-207`); salah → 401 (dianggap signed out).
- **Port:** jembatan bind port 0, mencetak `{"port":N}` ke stdout (hindari race `System.FreePort()`, `app.rs:208-217`).
- **SSE `/api/event`:** `content-type: text/event-stream`; frame pertama **`server.connected` dalam 2 s** (kalau tidak:
  `NotOpenCode` → `Link::Intercepted`, `sse.rs:234-262`, `worker.rs:106-113`); **`server.heartbeat` tiap ≤15 s**
  (stream diam 45 s diputus, `worker.rs:170`). Amplop: **`{id, type, created, location?, data}`** (`sse.rs:97-121`);
  `id` unik monoton (jadi `executionEventID`/`eventID`), `created` dalam ms (jadi `eventCreated`).
- **Reconnect:** tidak ada replay SSE; app menyinkronkan ulang lewat GET (`session/events/mod.rs:237-240`), jadi endpoint GET harus otoritatif.

### 4.2 ID
- Session dibuat oleh klien: `POST /api/session {id:"ses_…", location:{directory}, agent, model}` (`client.rs:503-515`),
  langsung disusul prompt ke id itu (`client.rs:525-531`). Jembatan menyimpan peta **dua arah persisten** `ses_… ↔ sessionId ACP`.
- Session lama dari `session/list` memakai `sessionId` ACP apa adanya (cek di Fase 0 tidak mengandung `/`, `key.rs:221`).
- ID pesan user = `id` yang dikirim klien di body prompt; ID langkah asisten dibuat jembatan.

### 4.3 ACP → event OpenCode
Aturan umum: **tulis ke store dulu, baru siarkan** (satu penulis), supaya `GET …/message` yang dipicu
`session.step.started` (`session/events/mod.rs:616-618`) selalu memuat step terbuka dengan teks berupa prefiks
dari yang sudah di-stream (`transcript.rs:130-144`). Satu prompt turn = satu langkah asisten. `ordinal` dihitung per jenis
(teks dan reasoning terpisah, `transcript.rs:506-515`).

| ACP | Event OpenCode |
|---|---|
| prompt diterima | `session.prompted` (`messageID` = id klien, `text`, `time.created`) → `session.execution.started` → `session.step.started` (`assistantMessageID`, `model`, `agent: "devin"`) |
| `agent_message_chunk` | blok baru (pertama kali, atau `messageId` berganti, atau jenis update berganti): `session.text.started` (`ordinal` baru) lalu `session.text.delta`; ditutup `session.text.ended` (teks penuh) |
| `agent_thought_chunk` | `session.reasoning.started` / `.delta` / `.ended`, pola yang sama |
| `tool_call` | `session.tool.input.started` → `session.tool.called` (`id`=`toolCallId`, nama & input sesuai §4.4) |
| `tool_call_update` in_progress | `session.tool.progress` (`metadata` lengkap, mengganti seluruh metadata; hanya berlaku saat Running) |
| `tool_call_update` completed/failed | kirim ulang `session.tool.called` bila input berubah, lalu `session.tool.success` / `.failed` (`content[]`, `metadata`, `error`) |
| `plan` | tool sintetis `todowrite`, `input.todos[{content,status}]`, dikirim `called` + `success` sekaligus (hanya yang Completed dibaca, `features/timeline-extras/src/todos.rs:93-110`) |
| `session_info_update` (title) | `session.renamed` (`title`) |
| `usage_update` | `session.usage.updated` dengan `cost` **angka** (`cost.amount` ACP; satuan dicek di Fase 0) |
| `available_commands_update`, `current_mode_update`, `config_option_update` | disimpan/diabaikan; bisa datang saat Idle |
| `session/request_permission` | `permission.asked` (`id`, `sessionID`, `action` = nama tool hasil pemetaan, `resources` dari `locations`, `message` = `title`, `metadata.input` **objek**, `save` hanya bila ada opsi `allow_always`) |
| permission dibalas / dibatalkan / turn berakhir | **`permission.replied`** (`requestID`) (`session/events/mod.rs:515-523`) |
| `stopReason: end_turn` | tutup blok terbuka → `session.step.ended` → `session.execution.succeeded` |
| `cancelled` | tool terbuka → `session.tool.failed`; permission tertunda → jawab `cancelled` + `permission.replied`; `step.ended` → `execution.interrupted` |
| `refusal`, `max_tokens`, `max_turn_requests`, error JSON-RPC, agent mati | `session.step.failed` (`error.message`) → `session.execution.failed` |

### 4.4 Nama tool (judul dari `parse.rs:44-59`, kartu dari `session-view/src/activity/rules.rs:56-80`)

| ACP `kind` | Nama OpenCode | Input |
|---|---|---|
| `read` | `read` | `filePath` = `locations[0].path` |
| `execute` | `bash` | `command` (dari `rawInput`), `description` = title |
| `search` | `grep` | `pattern` |
| `fetch` | `webfetch` | `url` |
| `edit`, satu diff, `oldText` ada | `edit` | `filePath`, `oldString`, `newString` (klien menghitung diff, `files.rs:143-148`) |
| `edit`, `oldText` null | `write` | `filePath`, `content` |
| `edit`, banyak diff | `patch` | `metadata.files[{file, patch (unified diff), additions, deletions, status}]` — **kelima field wajib** (`files.rs:136-139,158-170`); butuh generator unified diff di jembatan |
| `delete`, `move`, `think`, `switch_mode`, `other` | nama generik (`kind`) | `rawInput` apa adanya |

### 4.5 App → ACP

| Endpoint OpenCode | ACP |
|---|---|
| `POST /api/session` | `session/new {cwd, mcpServers: []}`; simpan peta ID |
| `POST /api/session/:id/agent`, `/model` | no-op, **wajib 2xx** (`client.rs:428-454`) |
| `POST /api/session/:id/prompt` | **langsung** balas `{data:{id}}` (id klien, ≤15 s, `client.rs:354-368`); lalu `session/prompt` (teks + file `data:`/`file://` sebagai `image`/`resource` sesuai `promptCapabilities`). Jika sibuk dan `delivery: queue|steer` → antrean (§6) |
| `POST /api/session/:id/interrupt?resume=true` | `session/cancel`; balas `{interrupted: true}` (`client.rs:486-488`) |
| `POST …/permission/:req/reply {decision}` | `{outcome:{outcome:"selected", optionId}}` dengan `optionId` dari opsi ber-`kind` `allow_once` / `allow_always` (fallback `allow_once`) / `reject_once` (fallback `reject_always`) |
| `GET /api/session` | `session/list` mengikuti `nextCursor`, `updatedAt` ISO → ms, bentuk `SessionInfo` (`parse.rs:17-38`), hormati query indeks (`worker.rs:38`) |
| `GET /api/session/:id/message` | dari store; session lama: `session/load` dulu, replay **hanya ke store** (tidak disiarkan), `time.created` sintetis monoton |
| `POST /api/auth` (privat jembatan: `/acp/status`, `/acp/authenticate`) | `authenticate {methodId: "devin-browser"}` |

## 5. Endpoint

Daftar final dikunci di Fase 0 dari rekaman nyata. Kelompok awal:

- **Implementasi penuh (Fase 1–3):** `/api/info`, `/api/event`, `/api/project` (gerbang boot; tiap proyek punya `canonical`/`worktree`,
  `boot.rs:259-267`, `project.rs:246-250`), `/api/location?location[directory]=…` (`{directory, project:{id,directory,canonical}}`),
  `/api/fs/list` (pemilih folder untuk server plugin, `features/projects/src/remote_picker/mod.rs:373-374`), `/api/session`
  (list/create, `?parentID=` → kosong), `/api/session/:id` (get/patch title/metadata/archived/delete), `…/message`
  (paging `limit`/`order`/`cursor` + `cursor.next`), `…/message/:id`, `…/prompt`, `…/interrupt`, `…/agent`, `…/model`,
  `…/permission` (GET), `…/permission/:id/reply`, `…/form` (GET, kosong), `…/view` (2xx), `…/inbox` (+ `DELETE`/`PATCH …/inbox/:id`),
  `/api/session/active`, `/api/agent` (satu agent), `/api/provider` + `/api/model` (satu model "Devin"), `/api/config` (minimal).
- **Stub aman** (array/objek kosong; dipastikan di Fase 0 bahwa klien tidak gagal): command, skill, mcp, integration, plugin,
  experimental/*, revert/fork/compact, worktree, credential.
- **Fase 2.5:** `vcs/*`, `fs/read`. **Fase 4:** `pty/*`.

## 6. State machine eksplisit (aturan `AGENTS.md`)

Satu event loop memiliki seluruh state; thread (stdout agent, koneksi HTTP, timer) hanya mengirim event.
Setiap mesin: `enum State` + `step(&mut State, Event) -> Effects`.

| # | Mesin | State |
|---|---|---|
| 1 | Proses agent | `Spawning → Initializing → Ready → AuthRequired → Exited{stderr}` |
| 2 | Auth | `Unknown → SignedOut → Authenticating → SignedIn / Failed` |
| 3 | Korelasi JSON-RPC (per request) | `Pending → Answered / AgentGone / TimedOut` |
| 4 | Turn per session | `Idle → Prompting → Streaming → Cancelling → Idle`; agent mati → `Failed` |
| 5 | Blok streaming | `None → Text{ordinal} / Reasoning{ordinal}` (menentukan `*.started`/`*.ended`) |
| 6 | Tool call | `Pending → Running → Completed / Failed / Cancelled` |
| 7 | Permission | `Asked → Replied / Cancelled` (selalu berakhir dengan `permission.replied`) |
| 8 | Antrean prompt | `Empty → Queued[n]` (dikirim saat turn → Idle; edit/hapus lewat inbox) |
| 9 | Load session | `Unloaded → Loading(replay) → Loaded / Failed` |
| 10 | Pelanggan SSE | `Connecting → Open → Closed` (konsumen lambat diputus) |
| 11 | Server HTTP / jembatan | `Binding → Serving → ShuttingDown` (stdin EOF / parent hilang → matikan grup proses agent) |
| 12 | Plugin (JS) per entri | `Stopped → Starting → Ready / Auth / Failed`, meniru `plugins/wsl/machine.js` |

## 7. Tahapan

| Fase | Isi | Selesai bila | Perkiraan |
|---|---|---|---|
| **0. Spike & verifikasi** | Proxy pencatat di depan `opencode` 2.3.2 lokal: rekam endpoint + payload nyata (`/api/project`, `/location`, halaman pesan, inbox, SSE) saat app terhubung; spike alias exe; skrip Devin: `session/new` + prompt, rekam `rawInput`, konten diff, opsi permission, satuan cost, format `sessionId`; ukur lama `session/load`. | Dokumen kontrak + contoh payload nyata | 1–1,5 hari |
| **1. Jembatan minimal** | `crates/acp-bridge` (client, http, sse, store, translate); edit `lib.rs`/`Cargo.toml`; endpoint boot (`info`, `project`, `location`, `fs/list`, `agent`, `model`, `session` create/list/get); resi prompt; peta ID; teks + reasoning; jembatan dijalankan manual dan ditambah lewat Settings › Servers. | Chat teks dengan Devin muncul di timeline | 3–4 hari |
| **2. Tool, diff, plan, permission, stop, antrean** | §4.3–§4.4 lengkap, `permission.asked`/`replied`, GET permission/form, cancel menutup tool & permission, antrean/inbox. | Devin edit file dengan izin dari dock; Stop & antrean bekerja | 3–4 hari |
| **3. Session, plugin, auth, cleanup** | Paginasi list, load + replay, `plugins/acp` + alias exe, auth, keluar saat stdin EOF / parent hilang. | Devin muncul otomatis; session lama terbuka; tidak ada proses yatim | 2,5–3 hari |
| **2.5 (opsional)** | `vcs/*` + `fs/read` (Review changes, file viewer). | Panel Review menampilkan perubahan Devin | 1–2 hari |
| **4 (opsional)** | Terminal, preset agent lain, pemilih model (`config_option`), mode. | Sesuai prioritas | — |

**Total MVP (Fase 0–3): 10–13 hari.**

## 8. Verifikasi (repo tanpa test otomatis)

- `scripts/guardrails.sh` (≤800 baris/file, layer crate, `forbid(unsafe_code)`, manifest workspace) dan `scripts/clippy.sh` (nol warning, patuh `clippy.toml`).
- `pwsh scripts/web.ps1 -Check` bila `pwsh` tersedia (memastikan jembatan tidak masuk build wasm).
- Jalankan app (`scripts/dev-fast.sh`) dan skenario: tambah proyek, tanya-jawab, edit file dengan izin, tolak izin, Stop di tengah,
  kirim susulan saat sibuk, tutup & buka ulang session, quit app lalu cek `pgrep -f "devin acp"` kosong, force-quit lalu cek lagi.
- `--snap`/`--tree` untuk tangkapan layar timeline bila perlu.

## 9. Risiko

- **Ketepatan kontrak JSON** (SSE, prompt, ID, page read): mitigasi rekaman Fase 0 + aturan "store dulu, baru siarkan".
- **Endpoint tak terduga** saat boot: mitigasi rekaman Fase 0 + stub.
- **Proses yatim di macOS** (job object hanya ada di Windows, `opencode-plugin-runtime/src/process/mod.rs:1-3`; quit memakai `fast_exit`): mitigasi keluar saat stdin EOF + pengawasan PID parent + matikan grup proses.
- **Lama `session/load`** melewati batas baca 15–30 s (`client.rs:316`, `client/http.rs:169`): mitigasi ukur di Fase 0; bila lambat, muat di latar belakang dan kembalikan halaman parsial.
- **Ekstensi Devin** (`_cognition.ai/*`): notifikasi diabaikan, request dibalas `-32601`. Iklankan `fs`/`terminal` false; jangan iklankan `subagents`/`notices`/`compaction`.
- **Kuota/biaya Devin** saat uji manual.
- **Sinkron upstream:** perubahan aditif + 3 edit kecil; konflik minim.
- **Aturan "samakan dengan app resmi":** app resmi tidak punya ACP; fitur khusus fork, ditandai di komentar.

## 10. Keputusan (4 Des 2026)

1. Titik masuk jembatan: subcommand tersembunyi di binary app (`--acp-bridge`).
2. Agent: Devin dulu (`devin acp`).
3. File tree / review / terminal: pemilih folder (`fs/list`) masuk MVP; Review + file viewer di Fase 2.5; terminal di Fase 4.
4. Kuota Devin boleh dipakai untuk uji coba.
5. Fork untuk dipakai sendiri dulu; konvensi upstream tetap diikuti.

## 11. Riwayat revisi

- **rev 1:** draft awal.
- **rev 2 (review Mythos 5.2 High, verdict approve with changes):** edit kecil di `apps/desktop` (alias exe, cabang `--acp-bridge`, dep non-wasm);
  kontrak SSE (`server.connected`, heartbeat, amplop lengkap); resi prompt & `/agent`+`/model`; peta ID persisten; endpoint wajib
  (`project`, `location`, `fs/list`, permission/form GET, message by id, paging, view, inbox); `permission.replied`; pemetaan nama tool & diff;
  antrean prompt; replay load tanpa siaran; auth; pembersihan proses; 12 state machine; crate digabung; estimasi 6,5–9 → 10–13 hari.