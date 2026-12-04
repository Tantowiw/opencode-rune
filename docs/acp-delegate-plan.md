# Plan: Delegasi ke agent ACP lewat MCP (orchestrator → Devin / omp / Pi)

Status: **rev 1: menunggu persetujuan.** Belum ada kode. Branch: `feat/acp-delegate` (dari `feat/acp-terminal`).

## 1. Tujuan

Sebuah orchestrator merencanakan dan me-review. Pekerjaan implementasi ia **delegasikan** ke agent ACP yang dijalankan fork ini (Devin dengan SWE-2 atau model lain, omp, Pi), lalu ia menerima hasilnya. Orchestrator bisa berupa:
- session Claude Agent (Opus 5.5 / Fable 5.2) di server OpenCode;
- agent OpenCode lain;
- Claude Code.

- Session delegasi tampil di app seperti session biasa (sidebar server Devin, di folder proyek yang sama). Pengguna bisa menontonnya secara langsung, menyetujui izin di dock, dan menghentikannya.
- Orchestrator menerima jawaban akhir agent, daftar file yang berubah, dan status (selesai, gagal, menunggu izin). Ia lalu bisa me-review, mengirim koreksi ke session yang sama, atau mendelegasikan task berikutnya.

**Bukan target:**
- berganti model lintas server di dalam satu session;
- agent ACP yang mendelegasikan balik;
- app web atau jarak jauh;
- persetujuan izin otomatis oleh orchestrator (lihat D3).

## 2. Arsitektur

```
Orchestrator ──MCP (stdio)──▶ opencode-desktop --acp-mcp ──HTTP + Basic auth──▶ jembatan yang dijalankan app ──ACP──▶ devin acp / omp acp / pi-acp
  (Claude Agent, Claude Code,      (proses baru per klien MCP,           (127.0.0.1, sudah ada:
   agent OpenCode)                  dijalankan oleh klien itu)              crates/acp-bridge)
```

- **Lewat jembatan yang sudah berjalan, bukan menjalankan `devin acp` sendiri.** Dengan begitu:
  - riwayat session tetap satu sumber;
  - session delegasi langsung tampil di app (jembatan sudah mengirim `session.created` lewat SSE);
  - izin tetap di dock;
  - pilihan model dan mode, terminal, dan arsip ikut berfungsi;
  - tidak ada dua proses Devin yang berebut kunci session yang sama.

  **Konsekuensinya, app harus sedang berjalan.** Tanpa app, tool menjawab dengan pesan yang jelas ("Buka OpenCode (Rune) dulu").
- **Penemuan jembatan.** Password tiap jembatan dibuat acak oleh plugin setiap kali jembatan dijalankan (`plugins/acp/app.js:99`), dan port-nya dipilih sistem. Karena itu jembatan sendiri yang menulis `endpoint.json` di folder datanya (`<data>/acp-bridge/<name>/endpoint.json`):
  - isinya `{port, password, pid, name, title, started}`;
  - izin 0600, ditulis atomik (tmp lalu rename), dihapus saat jembatan keluar;
  - server MCP membaca semua `acp-bridge/*/endpoint.json`, memeriksa apakah pid masih hidup, lalu memanggil `/api/info`;
  - folder datanya sama dengan milik app karena MCP adalah binary yang sama (build debug memakai `rune-opencode.debug`, rilis memakai `rune-opencode`).

  Alternatif yang ditolak:
  - plugin yang menulis berkasnya, karena JS plugin tidak bisa mengatur izin 0600;
  - MCP menjalankan jembatannya sendiri, karena session tidak tampil di app dan terjadi bentrok kunci session.
- **Keamanan.**
  - Password hanya ada di berkas 0600 milik pengguna, dan server MCP tidak membuka port apa pun (hanya stdio).
  - Tidak ada endpoint jembatan baru tanpa auth.
  - Proses lain milik pengguna yang sama bisa membaca berkas itu. Model ancamannya sama dengan token `gh` atau `devin` di disk.

## 3. Tool MCP (kontrak)

Semua tool kembali dalam **< 55 detik**, di bawah batas waktu tool MCP yang umum (diverifikasi di Fase 0). Pekerjaan panjang dipantau dengan memanggil `wait` berulang kali, dan notifikasi progres dikirim bila klien memberi `progressToken`.

| Tool | Input | Hasil |
|---|---|---|
| `list_agents` | — | `[{agent, title, state: ready/needs_login/starting, models: [{id, name}], default_model, modes: [{id, name}], default_mode}]` dari `/api/info`, `/api/model`, `/api/agent`, `/acp/status` |
| `delegate` | `{agent, task, directory, model?, effort?, mode?, title?, wait_seconds?}` | Membuat session (`POST /api/session` dengan `location.directory`), memasang model dan mode (`POST …/model`, `…/agent`), mengirim `task` (`POST …/prompt`), lalu menunggu sampai `wait_seconds` (bawaan 50). Hasil: **Status** |
| `wait` | `{session_id, wait_seconds?}` | Menunggu sampai idle, izin tertunda, atau batas waktu (`POST /api/experimental/session/:id/wait` berulang, tiap panggilan ≤ 12 detik). Hasil: **Status** |
| `follow_up` | `{session_id, message, wait_seconds?}` | Prompt lanjutan di session yang sama (koreksi atau review). Hasil: **Status** |
| `result` | `{session_id}` | Jawaban akhir lengkap (dipangkas 16 ribu karakter), diff per file dari turn terakhir (`GET …/diff`, dipangkas), dan ringkasan tool yang dipakai |
| `stop` | `{session_id}` | `POST …/interrupt`. Hasil: **Status** |

**Status** = `{session_id, agent, state: running | idle | needs_permission | failed | stopped, reply?: teks akhir (dipangkas 4 ribu), changed_files?: [path], permission?: {tool, ringkasan perintah}, error?}`.

- `needs_permission` berarti agent menunggu persetujuan di dock app. Orchestrator diberi tahu agar meminta pengguna menyetujuinya, atau mendelegasikan dengan mode Auto atau Bypass (D2, D3).
- Validasi: `agent`, `model`, dan `mode` harus ada di `list_agents`; `directory` harus folder yang ada. Kalau tidak, tool mengembalikan error yang menyebut pilihan yang tersedia.
- Judul session: `title`, atau baris pertama `task`, diberi awalan `⇢ ` supaya mudah dikenali di sidebar.

## 4. State machine eksplisit (aturan `AGENTS.md`)

- **Delegasi** (per session, di proses MCP): `Creating → Configuring{langkah} → Prompting → Running{sejak} → Done{Idle | Failed{pesan} | Stopped}`. Ada satu `enum` dan satu `step(&mut State, Event) -> Effects`; HTTP dikembalikan sebagai efek. State yang hilang karena MCP di-restart dibangun ulang dari jembatan (`GET /api/session/:id`, `…/permission`, `…/message`), karena jembatanlah sumber kebenarannya.
- **Koneksi MCP:** `AwaitingInitialize → Ready → Closed`.
- **Berkas endpoint jembatan:** ditulis saat `Life::Serving`, dihapus saat `Closing`. Ini dipasang ke state machine 11 yang sudah ada, bukan flag baru.

## 5. Komponen dan file

- **`crates/acp-bridge/src/endpoint.rs`** (baru, kecil): menulis dan menghapus `endpoint.json` (0600 lewat `OpenOptionsExt` yang aman, tanpa `unsafe`). Dipanggil dari `bridge.rs run` dan `admin.rs shutdown`.
- **`crates/acp-mcp`** (crate baru, `#![forbid(unsafe_code)]`, setiap file ≤ 800 baris):
  - `mcp.rs`: JSON-RPC stdio (`initialize`, `tools/list`, `tools/call`, `ping`, `notifications/progress`, `notifications/cancelled`);
  - `discover.rs`: penemuan jembatan;
  - `client.rs`: klien HTTP ke jembatan, memakai klien di `opencode-kit` kalau lapisan arsitekturnya mengizinkan (dicek di Fase 0), kalau tidak `ureq` minimal;
  - `delegate.rs`: state machine dan perangkaian status;
  - `tools.rs`: skema tool.
- **`apps/desktop/src/workspace/lifecycle/launch/acp_mcp.rs`**: cabang `--acp-mcp` di `run_native`, seperti `--acp-bridge`.
- **Pendaftaran.** Saya tidak mengubah konfigurasimu tanpa izin.
  - OpenCode: `~/.config/opencode/opencode.json` → `"mcp": {"agents": {"type": "local", "command": ["<app>/Contents/MacOS/opencode-desktop", "--acp-mcp"], "enabled": true}}`.
  - Claude Code: `claude mcp add agents -- "<app>/Contents/MacOS/opencode-desktop" --acp-mcp`.
- **Skill orchestrator** (`~/.config/opencode/skills/delegate-to-agents/SKILL.md`, dan untuk Claude Code juga): kapan mendelegasikan, cara menulis task (konteks, file terkait, kriteria selesai, larangan), memantau dengan `wait`, me-review dengan `result` dan diff, mengirim koreksi lewat `follow_up`, dan larangan mengedit file yang sama selama delegasi berjalan.
- **Dokumen:** kontrak di `docs/acp-contract.md` §16, laporan di `docs/acp-progress.md`.

## 6. Tahapan

| Fase | Isi | Selesai bila |
|---|---|---|
| **0: Spike** | (a) Apakah session **Claude Agent** di server OpenCode bisa memakai tool MCP dari `opencode.json`? Diuji dengan MCP stub. Kalau tidak bisa, orchestrator Opus dijalankan lewat **Claude Code** (`claude mcp add`) atau lewat agent OpenCode biasa. (b) Batas waktu panggilan tool MCP di OpenCode dan Claude Code. (c) Lapisan crate (`scripts/arch-check.sh`) untuk `acp-mcp` → `opencode-kit`. | Jawaban tertulis di kontrak §16 |
| **1: Inti** | `endpoint.json` di jembatan; `--acp-mcp` dengan `list_agents`, `delegate`, `wait`, `result`, `stop` | Klien MCP (skrip Bun): delegasi Devin task kecil → session tampil di app → `idle` dengan jawaban dan file berubah; tanpa app → error jelas; dua jembatan (Devin dan omp) ditemukan |
| **2: Lengkap** | `follow_up`, notifikasi progres, `needs_permission` beserta isi permintaan, validasi model dan mode, pemangkasan hasil, rekonstruksi state setelah MCP di-restart | Uji: izin tertunda terlapor, lalu disetujui di app, lalu `wait` kembali `idle`; `stop` di tengah turn |
| **3: Ujung ke ujung** | Pendaftaran (dengan izinmu), skill orchestrator | Opus merencanakan task kecil di repo uji, Devin mengerjakan, Opus me-review diff, lalu mengirim satu koreksi lewat `follow_up` |
| **4: Opsional** | Delegasi paralel (beberapa session Devin, omp, Pi sekaligus; Pi hanya satu session aktif); worktree per delegasi supaya edit tidak bentrok; tautan dari session orchestrator ke session delegasi | Sesuai prioritas |

## 7. Verifikasi (repo tanpa test otomatis)

- clippy `-D warnings` bersih di crate yang disentuh, `scripts/guardrails.sh` 11/11.
- Klien MCP skrip (Bun, stdio) terhadap app sungguhan (Drive, data terisolasi) dan Devin asli dengan task kecil. Model default Devin dipakai karena kuota (lihat risiko).
- Pemeriksaan UI: session delegasi tampil di sidebar, izin di dock, `stop` menghentikan turn.
- Session uji Devin dihapus sesudahnya (hanya yang folder kerjanya scratchpad sesi ini).

## 8. Risiko

- **Kuota:** setiap delegasi memakai kuota Devin dan juga kuota orchestrator. Sebelumnya kuota mingguan Devin untuk model non-GPT pernah habis. **SWE-2 sendirian mungkin terkena batas itu,** sedangkan model default Devin (Fusion GPT-6.2 + SWE-2) jalan lewat plan ChatGPT-mu (D5).
- **Edit bersamaan:** orchestrator dan Devin bisa mengedit file yang sama pada saat bersamaan. Skill melarang orchestrator mengedit selama delegasi berjalan; isolasi worktree ada di Fase 4.
- **Izin menghentikan kerja tanpa pengawasan:** dengan mode Accept edits, perintah shell Devin menunggu persetujuan di app (D2, D3).
- **Claude Agent mungkin tidak meneruskan MCP dari OpenCode:** dijawab di Fase 0, dengan Claude Code sebagai jalur cadangan.
- **Batas waktu tool:** ditangani dengan `wait` berulang (< 55 detik per panggilan).
- **App harus berjalan:** jembatan hidup bersama app.

## 9. Keputusan yang dibutuhkan

- **D1, orchestrator pertama untuk uji ujung ke ujung:** Claude Agent di OpenCode (kalau Fase 0 lolos), Claude Code, atau keduanya.
- **D2, mode bawaan session delegasi:** *Accept edits* (aman; perintah shell minta izin di app), *Auto* (Devin menyetujui yang ia nilai aman), atau *Bypass* (tanpa izin). Orchestrator tetap bisa memilih per delegasi.
- **D3, apakah orchestrator boleh menyetujui izin lewat MCP:** saran: **tidak** (izin tetap di tanganmu), dengan pengaturan opsional nanti.
- **D4, isolasi worktree per delegasi:** sekarang, atau Fase 4.
- **D5, model bawaan Devin untuk delegasi:** model default Devin (Fusion: GPT-6.2 Sol + SWE-2, dibayar plan ChatGPT), atau SWE-2 langsung (bisa terkena batas kuota).