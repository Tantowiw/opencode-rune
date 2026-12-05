# Plan: Delegasi ke agent ACP lewat MCP (orchestrator → Devin / omp / Pi)

Status: **rev 3: disetujui 5 Des 2026 (semua usulan §9 dipakai), dieksekusi. Fase 0, 1 dan 2 selesai (laporan `docs/acp-progress.md`, kontrak `docs/acp-contract.md` §16); Fase 3 (pendaftaran, skill, Settings) menunggu izin pengguna.** Branch: `feat/acp-delegate` (dari `feat/acp-terminal`). Rev 3 memasukkan review Mythos 5.2 High (§12); `B` = `crates/acp-bridge/src`.

## 1. Tujuan

Sebuah orchestrator merencanakan dan me-review. Pekerjaan ia **delegasikan** ke agent ACP yang dijalankan fork ini (Devin, omp, Pi) sesuai **peran** yang disetel pengguna (implementer, reviewer, explorer, …), lalu ia menerima hasilnya. Orchestrator bisa berupa Claude Code, agent OpenCode, atau Claude Agent di OpenCode kalau Fase 0 membuktikan ia bisa memakai MCP.

- Session pekerja tampil di app seperti session biasa: bisa ditonton, izinnya di dock, bisa dihentikan.
- Orchestrator menerima jawaban akhir, perubahan file (dari git), dan status (berjalan, antre, menunggu izin, selesai, gagal, macet).

**Bukan target:** berganti model lintas server di satu session; persetujuan izin oleh orchestrator (dibuat **mustahil**, §2); DAG task dan decision gate ala Orca; app web atau jarak jauh.

## 2. Arsitektur dan keamanan

```
Orchestrator ──MCP stdio──▶ opencode-desktop --acp-mcp ──HTTP + token delegasi──▶ jembatan di app ──ACP──▶ devin / omp / pi-acp
```

- **Lewat jembatan yang sudah berjalan**, bukan menjalankan agent sendiri: satu sumber riwayat, session tampil di app, izin di dock, tidak ada bentrok kunci session. **App harus berjalan;** tanpa app tool menjawab dengan pesan jelas.
- **Token delegasi, bukan password (H1).** Password jembatan membuka semuanya: menjawab izin (`B/routes.rs:75`), hapus session, baca berkas apa pun (`B/files.rs:91-98`), menjalankan shell lewat terminal (`B/http.rs:203`). Jadi saat mulai, jembatan membuat **token kedua** (128 bit acak) khusus delegasi:
  - `Guard` menerima password atau token, dan menandai lingkup permintaan. Pemeriksaan lingkup ada di `serve_connection` **sebelum** rute berkas dan terminal dijawab.
  - Lingkup delegasi hanya: `api/info`, `acp/status`, `api/model`, `api/agent`, buat/baca session, `session/active`, `prompt`, `interrupt`, `message`, `permission` (GET saja), `inbox` (GET), `vcs/status`, `vcs/diff`, `api/event`, dan rute baru `acp/delegate/*` (§5).
  - Akibatnya orchestrator **tidak bisa** menyetujui izin atau menjalankan shell lewat jembatan, sekalipun ia membaca berkas endpoint. D3 rev 2 hilang: izin selalu di tangan pengguna.
- **Penemuan jembatan (H5, M4).** Jembatan menulis `<data>/acp-bridge/<name>/endpoint.json` = `{port, token, name, title, bridge_version, one_session}`:
  - ditulis setelah `http::serve` berhasil (`B/bridge.rs:129-132`), atomik (tmp lalu rename), 0600 di Unix; di Windows mengandalkan ACL folder profil;
  - dihapus saat `quit` (`B/admin.rs:150`) hanya kalau masih miliknya. Berkas basi itu normal (crash, `TerminateProcess` di Windows), jadi **keaktifan dicek dengan `GET /api/info` ber-token** yang `acp.agent`-nya cocok, bukan cek pid (butuh `unsafe`, dan pid bisa dipakai ulang). `bridge.lock` tidak pernah disentuh (`B/store.rs:39-40`);
  - pada koneksi ditolak atau 401, berkas dibaca ulang (plugin me-restart jembatan dengan port dan password baru, `plugins/acp/app.js:99`);
  - versi jembatan yang beda dari MCP → ditolak dengan pesan jelas.
- **Folder data (H5).** Folder data bergantung pada jenis build (`rune-opencode.debug`, `rune-opencode`, beta/stable/PR; `apps/desktop/src/workspace/system/dirs.rs:33-66`) dan `RUNE_DIRS_ROOT`. Maka:
  - `--acp-mcp` menerima `--data-dir` dan `RUNE_DIRS_ROOT`, bawaannya folder build itu sendiri;
  - kalau tidak ketemu, pesan menyebut folder yang dicari dan memindai folder `rune-opencode*` lain ("ada jembatan untuk build X; daftarkan MCP dari app itu").

## 3. Tool MCP

**Bentuk server (M5).** JSON-RPC per baris di stdio; stdout hanya untuk MCP (dipastikan tidak ada cetakan dari `run_native` sebelum cabang flag, `apps/desktop/src/lib.rs:352-357`). Satu event loop; panggilan tool berjalan bersamaan (mis. `stop` saat `wait` terbuka), pembacanya tidak pernah ikut menunggu. Kegagalan tool dilaporkan sebagai hasil `isError`, bukan error JSON-RPC. `notifications/cancelled` hanya mengakhiri penantian, **tidak** menghentikan turn agent. Progres dikirim hanya kalau ada `progressToken`. stdin EOF → MCP keluar, session terus berjalan.

**Batas waktu (H4).** Satu tenggat per panggilan tool, bawaan 50 detik, bisa diubah lewat env `ACP_MCP_WAIT_SECONDS` di perintah MCP (Claude Code bisa jauh lebih lama dari OpenCode; diukur di Fase 0). `delegate` mengembalikan `running` begitu prompt diterima kalau sisa waktunya pendek. Status yang habis waktu itu ringkas, tanpa teks jawaban.

| Tool | Input | Hasil |
|---|---|---|
| `list_agents` | — | `[{agent, title, state, one_session, busy, models: [{id, name, efforts}], default_model, modes: [{id, name}], default_mode}]` |
| `roles` | — | Peran yang berlaku dan asalnya (global/proyek), dengan hasil validasinya. **Hanya baca** lewat MCP (M7) |
| `delegate` | `{role? \| agent+model?+effort?+mode?, task, directory, worktree?: current \| new, title?, strict?: true, force?: false, wait_seconds?}` | **Status** |
| `wait` | `{session_ids: [..], wait_seconds?}` | Kembali saat **salah satu** berubah status atau tenggat habis: `[Status]` |
| `follow_up` | `{session_id, message, wait_seconds?}` | **Status** (`queued` kalau turn masih berjalan, `B/prompt.rs:40-46`) |
| `result` | `{session_id, offset?}` | Jawaban akhir penuh (dipotong 16 ribu karakter, `truncated`, `offset`), diff git sejak titik dasar, ringkasan tool |
| `review` | `{target_session, role?: "reviewer", focus?, wait_seconds?}` | **Status**, dengan temuan di `reply` (§3a) |
| `stop` | `{session_id}` | `POST …/interrupt` → **Status** |
| `worktree_remove` | `{session_id \| path}` | Menghapus worktree delegasi; **menolak** kalau kotor atau belum di-merge |

**Status** = `{session_id, agent, role?, state: running | queued | needs_permission | idle | failed | stopped | stalled, effective: {model, effort, mode}, reply?, changed_files?, base?, worktree?: {path, branch}, permission?: {tool, ringkasan}, waiting_since?, error?, reviewer_modified?}`.

**Langkah `delegate`** (state machine §4):
1. **Validasi** `agent`, `model`, `effort` (per model, bukan daftar global), `mode` terhadap katalog agent itu. Id model diterima dalam bentuk mentah agent (`anthropic/claude-opus-5-5`), bentuk app (`omp/anthropic/…`), dan akhiran `@fast` Devin (`B/config.rs:93-98`).
2. **Agent satu-session (H6):** Pi dan sejenisnya (`one_session` di `/api/info`) **ditolak** selama `GET /api/session/active` tidak kosong, karena membuka session baru di sana menggagalkan turn lain, termasuk punya pengguna (`B/single.rs:26-48`). Kecuali `force: true`.
3. **Titik dasar:** catat `HEAD` dan `git status --porcelain` (folder git); buat worktree kalau `worktree: new` (§3b).
4. **Buat session dengan id sendiri** (`ses_…`, format `B/ids.rs:30-32`): mengulang dengan id yang sama itu idempoten (`B/routes.rs:127-139`), jadi 503 karena `session/new` lambat tidak menghasilkan session ganda.
5. **Pilihan diverifikasi (H2):** satu `POST …/model {model:{id, variant}, agent}`, lalu `GET /api/session/:id` dan bandingkan `model.id`, `model.variant`, `agent` (`B/session.rs:209-214`). Tidak cocok → error dan **tidak** ada prompt, kecuali `strict: false`. Ini perlu, karena jembatan diam-diam membuang pilihan yang tak dikenal, ditolak agent, atau saat katalog belum ada (`B/config.rs:340-410`).
6. **Tandai session sebagai delegasi** (`POST /acp/delegate/mark`, §5): judul `⇢ …` dipasang oleh jembatan dan tidak ditimpa nama dari agent (M3).
7. **Prompt**, lalu tunggu (§4).

**Definisi hasil (M8):**
- **Selesai** = id prompt delegasi ada di transkrip, diikuti pesan `idle` ber-`outcome` (`B/prompt.rs:261-268`). `POST …/wait` jembatan **tidak** dipakai: ia membalas 204 kosong untuk idle, tenggat, dan session tak dikenal, tidak bangun untuk izin, dan bisa melaporkan idle sebelum turn mulai (H3).
- **`reply`** = bagian teks sesudah bagian tool terakhir di pesan asisten turn itu (`B/stream.rs:255-261`). Kegagalan dari `error.message` pesan dan `outcome` session. Pi melaporkan error sebagai teks biasa; skill orchestrator diberi tahu.
- **`changed_files` dan diff dari git (M1)**, terhadap titik dasar, lewat `vcs/status` dan `vcs/diff` jembatan atau `git` langsung. Diff per turn jembatan (`GET …/diff`) tidak melihat perubahan lewat shell dan bisa terpotong, jadi hanya dipakai untuk folder non-git. Untuk `worktree: current`, Status menyebut bahwa diff ikut berisi perubahan pengguna yang belum di-commit.
- **Macet (M6):** turn tanpa batas waktu (`B/prompt.rs:155`) dan izin tak terjawab membuat session `running` selamanya. Status membawa `waiting_since` dan isi izin; setelah `max_runtime` per peran, MCP melaporkan `stalled` **tanpa** menghentikan turn.
- **Session terkunci** Devin (409, `B/prompt.rs:29-31`) → error jelas.

## 3a. Peran

Peran disetel sekali; orchestrator cukup menyebut perannya. File `~/.config/opencode/agent-roles.json`:

```json
{
  "version": 1,
  "roles": {
    "implementer": { "agent": "devin", "model": null, "effort": null, "mode": "accept edits", "worktree": "new", "max_runtime_minutes": 45, "max_parallel": 2 },
    "reviewer":    { "agent": "omp",   "model": "anthropic/claude-opus-5-5", "mode": "plan", "max_runtime_minutes": 15 },
    "explorer":    { "agent": "devin", "model": null, "mode": "ask", "worktree": "current" }
  },
  "default_role": "implementer"
}
```

- `model: null` = model default agent (Devin: Fusion, dibayar plan ChatGPT).
- **Validasi saat file dibaca**, per agent: mode Devin `accept edits | auto | ask | plan | bypass permissions` (`B/config.rs:111-120`), omp `default | plan`, Pi tanpa mode. Model dan effort dicek terhadap katalog yang berjalan. `roles` menampilkan kesalahannya.
- **Per proyek** (`<repo>/.opencode/agent-roles.json`) **hanya boleh membatasi** (M7): menurunkan mode ke yang lebih ketat, menurunkan `max_parallel`, atau mematikan peran. Repo yang di-clone tidak bisa menaikkan peran ke Bypass atau model mahal.
- **`max_parallel`** per peran membatasi delegasi bersamaan (kuota, L7).
- **Explorer bawaan bukan Pi:** Pi tidak punya mode dan tidak pernah bertanya sebelum menulis atau menjalankan shell (`docs/acp-contract.md` §14), dan satu-session (H6). Pi tetap bisa dipakai lewat peran buatan sendiri.
- **Settings "Agent roles"** (Fase 3) menyunting file global ini. Tool MCP tidak bisa mengubahnya.

## 3b. Worktree (M2)

- `worktree: new` → `git worktree add -b delegate/<slug>-<6 hex> <repo>.worktrees/<slug>-<6 hex> HEAD`. Slug dari judul (huruf kecil, `[a-z0-9-]`, ≤ 40), akhiran acak mencegah bentrok.
- **Berbasis HEAD**: perubahan yang belum di-commit tidak ikut, dan berkas yang di-ignore (`.env`, `node_modules`, `target/`) tidak ada, sehingga build mulai dingin. Ini ditulis di Status dan di skill.
- **Merge kembali oleh orchestrator atau pengguna**, bukan otomatis. Skill menjelaskan caranya (review → `git merge` atau cherry-pick di repo utama).
- **Tidak ada pembersihan otomatis**; `worktree_remove` menolak kalau kotor atau branch belum di-merge.
- **Di app:** jembatan sekarang menganggap worktree proyek terpisah (id dari hash path, `sandboxes: []`, `B/ids.rs:81-84`, `B/payload.rs:48`). Fase 2 menambahkan pelaporan worktree sebagai **sandbox** proyek induknya, supaya app mengelompokkannya di bawah proyek yang sama (`crates/opencode-kit/src/project.rs:44-62`).

## 3c. Review (H7)

- **Mode hanya-baca tidak dijamin.** Belum ada rekaman yang membuktikan `plan`/`ask` Devin atau `plan` omp memblokir tulis dan shell. Fase 0 merekamnya per agent dan mode; sampai terbukti, mode dianggap **anjuran**.
- Maka reviewer berjalan di **worktree sekali pakai yang terlepas** (`git worktree add --detach`) pada commit implementer, atau, untuk perubahan yang belum di-commit, pada salinan hasil `git stash create`. Reviewer tidak pernah berjalan di worktree implementer.
- `review` mencatat `git status --porcelain` dan HEAD sebelum dan sesudah, lalu melaporkan `reviewer_modified: true` kalau ada yang berubah. Worktree sekali pakai dihapus sesudahnya kalau bersih.
- Task review berisi task asli, diff git (dipotong dengan aman di batas karakter, ditandai `truncated`), dan `focus`. Temuan kembali sebagai `reply`, dan orchestrator meneruskannya ke implementer lewat `follow_up`.

## 4. State machine eksplisit

- **Penemuan** (per agent): `Unknown → Found{endpoint} → Stale{sejak}`; `Stale` dibaca ulang saat koneksi ditolak atau 401.
- **Pemantau event** (per jembatan): satu `GET /api/event` per jembatan (`B/sse.rs`) dengan `Connecting → Live → Backoff{n}`. Status session diturunkan dari `session.execution.*`, `permission.asked/replied`, `session.inbox.*`. Ini dasar `wait` untuk banyak session sekaligus tanpa membuka N koneksi (batas 64, `B/http.rs:35`), dan sumber teks progres.
- **Delegasi** (per session): `Validating → Preparing{titik dasar, worktree} → Creating → Configuring → Verifying → Marking → Prompting → Watching{Running | Queued | NeedsPermission{sejak} | Stalled} → Done{Idle | Failed{pesan} | Stopped}`. Satu `enum` dan satu `step(&mut State, Event) -> Effects`; HTTP dan git dikembalikan sebagai efek. Sumber kebenaran tetap jembatan: state yang hilang (MCP di-restart) dibangun ulang dari `GET /api/session/:id`, `…/permission`, `…/message`.
- **Koneksi MCP:** `AwaitingInitialize → Ready → Closed`.

## 5. Komponen dan file

- **Jembatan (`crates/acp-bridge`):**
  - `endpoint.rs` (baru): token delegasi, tulis dan hapus `endpoint.json`;
  - `http.rs`: `Guard` menerima password atau token, lingkup diperiksa sebelum rute berkas dan terminal;
  - `/api/info.acp` ditambah `one_session`;
  - `POST /acp/delegate/mark {sid, title}`: `Meta.delegated` di peta, judul `⇢ …` dipasang jembatan dan tidak ditimpa `session_info_update` atau penyegaran daftar (`B/stream.rs:74-77`, `B/list.rs:244-246`);
  - Fase 2: worktree dilaporkan sebagai sandbox proyek induk.
- **`crates/acp-mcp`** (baru, `#![forbid(unsafe_code)]`, tiap file ≤ 800 baris; memakai **`ureq`** yang sudah ada di workspace, bukan `opencode-kit` yang menarik `rune` dan TLS):
  - `mcp.rs` (JSON-RPC stdio, event loop, konkurensi, cancel, progres);
  - `discover.rs`, `events.rs` (pemantau SSE), `client.rs`;
  - `delegate.rs`, `roles.rs`, `git.rs` (titik dasar, worktree, diff);
  - `tools.rs` (skema).
  - Pembacaan jam dinding memakai allow lokal seperti `B/ids.rs:19-20`; crate ditambahkan ke anggota workspace.
- **`apps/desktop/src/workspace/lifecycle/launch/acp_mcp.rs`:** cabang `--acp-mcp`, seperti `--acp-bridge`.
- **Pendaftaran** (dengan izinmu): `opencode.json` `mcp.agents = {type: "local", command: [<app>/Contents/MacOS/opencode-desktop, "--acp-mcp"]}`, dan/atau `claude mcp add agents -- <app>/Contents/MacOS/opencode-desktop --acp-mcp`.
- **Skill orchestrator:** kapan mendelegasikan, cara menulis task (konteks, berkas, kriteria selesai, larangan), menunggu dengan `wait`, me-review dengan `review` dan `result`, `follow_up`, merge worktree, larangan mengedit tree yang sama selama delegasi berjalan, dan **larangan mendaftarkan MCP ini di Devin/omp/Pi** agar pekerja tidak mendelegasikan lagi (L6).
- **Dokumen:** kontrak `docs/acp-contract.md` §16, laporan `docs/acp-progress.md`.

## 6. Tahapan

| Fase | Isi | Selesai bila |
|---|---|---|
| **0: Spike** | (a) Orchestrator: MCP stub yang tidurnya 70 detik, dipasang lewat tiga jalur: `opencode.json`, `claude mcp add` (kalau-kalau Claude Agent membaca konfigurasi Claude Code), dan agent OpenCode biasa dengan provider Anthropic. Sekalian mengukur batas waktu tool. (b) **Mode hanya-baca:** per agent dan mode (Devin `plan`/`ask`, omp `plan`), coba tulis berkas dan perintah shell, rekam hasilnya. (c) Apakah session di folder yang belum dibuka di server itu muncul di sidebar. (d) Umur proses `--acp-mcp` di Windows terhadap update app (M9). Semua uji Devin memakai model default (kuota) | Jawaban tertulis di kontrak §16; jalur orchestrator dipilih |
| **1: Jembatan + inti** | Token delegasi dan lingkupnya, `endpoint.json`, `one_session`, `mark`; MCP: penemuan, pemantau event, `list_agents`, `roles` (baca), `delegate` (validasi, id sendiri, verifikasi pilihan, titik dasar), `wait` banyak session, `result` dari git, `stop` | Skrip klien MCP (Bun, dev script tanpa asersi): delegasi Devin task kecil → session `⇢` tampil di app → `idle` dengan jawaban dan berkas berubah; pilihan yang salah ditolak; tanpa app → pesan jelas; token tidak bisa menjawab izin atau membaca berkas |
| **2: Lengkap** | `follow_up` dan `queued`, `needs_permission` dengan isinya, `stalled`, progres, rekonstruksi setelah MCP di-restart; worktree (`new`, `worktree_remove`, sandbox di app); `review` di worktree sekali pakai dengan `reviewer_modified`; Pi `one_session` + `force` | Izin tertunda terlapor, disetujui di app, `wait` kembali `idle`; `stop` di tengah turn; delegasi paralel dua implementer di worktree masing-masing; review menghasilkan temuan tanpa mengubah tree |
| **3: Ujung ke ujung** | Pendaftaran (dengan izinmu), skill orchestrator, Settings "Agent roles" | Orchestrator merencanakan task kecil di repo uji → implementer Devin → reviewer → satu `follow_up` → laporan; pengguna merge |
| **4: Opsional** | Tautan dari session orchestrator ke session pekerja di app; DAG task; notifikasi "pekerja butuh izin" | Sesuai prioritas |

## 7. Verifikasi (repo tanpa test otomatis)

- clippy `-D warnings` bersih di crate yang disentuh, `scripts/guardrails.sh` 11/11.
- Skrip klien MCP terhadap app sungguhan (Drive dengan `RUNE_DIRS_ROOT` yang juga diberikan ke `--acp-mcp`) dan Devin asli dengan task kecil, model default.
- Pemeriksaan UI: session delegasi tampil dan bertanda `⇢`, izin di dock, `stop` menghentikan turn, worktree terkelompok di proyeknya.
- Session uji Devin dan worktree uji dihapus sesudahnya (hanya yang di scratchpad sesi ini).

## 8. Risiko

- **Kuota:** tiap delegasi memakai kuota agent dan orchestrator; jembatan tidak melaporkan pemakaian. `max_parallel` per peran; model default Devin dibayar plan ChatGPT, SWE-2 sendirian bisa terkena batas mingguan.
- **Izin menghentikan kerja tanpa pengawasan:** dengan Accept edits, Devin minta izin untuk tiap perintah shell yang tidak aman, jadi kebanyakan task berhenti di build atau test pertama sampai kamu menyetujui. Status `needs_permission` + `waiting_since` membuatnya terlihat; mode per peran memutuskan.
- **Mode hanya-baca bisa tidak ditegakkan:** ditangani dengan worktree sekali pakai dan `reviewer_modified`.
- **Claude Agent mungkin tidak memakai MCP dari OpenCode:** jalur cadangan Claude Code, lalu agent OpenCode biasa.
- **App harus berjalan;** MCP dan app dari build berbeda tidak saling menemukan (pesan jelas).
- **Pi satu-session:** ditolak saat sibuk kecuali `force`.

## 9. Keputusan (disetujui 5 Des 2026: semua usulan di bawah dipakai)

- **D1, orchestrator uji pertama:** setelah Fase 0. Usul: Claude Code (pasti mendukung MCP dan batas waktunya bisa diatur), plus Claude Agent kalau lolos.
- **D2, mode bawaan per peran:** usul implementer **Accept edits** (aman, butuh persetujuanmu untuk shell), reviewer/explorer `plan`/`ask`. Alternatif implementer: Auto (Devin menyetujui yang ia nilai aman).
- **D4, worktree:** usul implementer `new` secara bawaan (wajib untuk paralel), explorer `current`.
- **D5, model yang tidak tersedia** (mis. kuota habis): usul **gagal dengan pesan jelas** (`strict`), bukan diam-diam pindah ke model default.
- **D6, peran bawaan:** implementer Devin (model default), reviewer omp + Opus (butuh `/login` di omp), explorer Devin mode Ask.
- **D7, konfigurasi peran:** global, ditambah file proyek yang hanya boleh membatasi.
- ~~D3~~: dihapus; orchestrator tidak bisa menyetujui izin karena token delegasi tidak mencakupnya.

## 10. Riwayat revisi

- **rev 1:** rancangan awal (MCP `delegate` lewat jembatan).
- **rev 2:** peran yang dapat dikonfigurasi (orchestrator, implementer, reviewer, explorer), mengikuti orchestration Orca.
- **rev 3:** review Mythos 5.2 High (§12).

## 11. Pertanyaan terbuka (dijawab di Fase 0)

1. Apakah Claude Agent di OpenCode memakai MCP dari `opencode.json` atau dari konfigurasi Claude Code?
2. Apakah `plan`/`ask` Devin dan `plan` omp benar-benar memblokir tulis dan shell?
3. Apakah session yang dibuat di folder yang belum pernah dibuka di server itu muncul di sidebar?
4. Bisakah halaman Settings plugin menulis ke `~/.config/opencode/`, dan apakah server resmi menoleransi berkas asing di sana?

## 12. Review Mythos 5.2 High dan penanganannya

| # | Temuan | Penanganan |
|---|---|---|
| H1 | `endpoint.json` membagikan password utama (izin, hapus, baca berkas, shell) | Token delegasi berlingkup, diperiksa sebelum rute berkas dan terminal (§2); D3 dihapus |
| H2 | Pilihan model, effort, mode gagal diam-diam | Verifikasi lewat `GET /api/session/:id` sebelum prompt, `strict`, effort per model, `effective` di Status (§3) |
| H3 | `POST …/wait` ambigu dan tak bangun untuk izin | Pemantau SSE per jembatan; definisi selesai (§3, §4) |
| H4 | Anggaran < 55 detik tak terpenuhi; polling mahal | Tenggat per panggilan, id session sendiri (idempoten), batas lewat env, Status ringkas (§3) |
| H5 | Folder data tidak sama antar build dan peluncur | `--data-dir`/`RUNE_DIRS_ROOT`, pindai folder saudara, cek versi (§2) |
| H6 | Delegasi ke Pi menggagalkan turn lain | `one_session` di `/api/info`, ditolak saat sibuk kecuali `force`; explorer bawaan bukan Pi (§3, §3a) |
| H7 | Reviewer "hanya baca" tidak ditegakkan | Spike Fase 0, worktree sekali pakai, `reviewer_modified` (§3c) |
| M1 | Diff per turn melewatkan perubahan shell | Diff dari git terhadap titik dasar (§3) |
| M2 | Worktree kurang terspesifikasi; tampil sebagai proyek lain | Spesifikasi §3b, `worktree_remove`, sandbox di Fase 2 |
| M3 | Judul `⇢` ditimpa | `mark` dan `Meta.delegated` di jembatan (§5) |
| M4 | Siklus hidup berkas endpoint | Ditulis setelah serve, dihapus saat quit, keaktifan lewat `/api/info`, baca ulang saat 401 (§2) |
| M5 | Bentuk server MCP | Event loop, konkurensi, `isError`, cancel hanya menunggu (§3) |
| M6 | Pekerjaan tanpa pengawasan bisa menggantung | `waiting_since`, `stalled` setelah `max_runtime`, mode per peran (§3, §3a) |
| M7 | Berkas peran: repo bisa menaikkan hak, MCP bisa menyunting peran | Proyek hanya membatasi; `roles` hanya baca; validasi saat dibaca; bentuk id model; `version` (§3a) |
| M8 | "Jawaban akhir" tidak terdefinisi; `queued` | Definisi `reply`, sumber error, status `queued` (§3) |
| M9 | Proses MCP berumur panjang vs update Windows | Spike Fase 0 (d) |
| L1–L8 | `ureq` bukan `opencode-kit`; anggota workspace dan allow jam; skrip Bun tanpa asersi; celah state machine; session terkunci; rekursi; kuota; pemotongan | Masing-masing di §3–§5 |