# Prompt eksekusi: integrasi ACP (Devin) — untuk agent pelaksana

Dokumen ini berisi prompt untuk AI agent yang mengeksekusi `docs/acp-plan.md`. Eksekusi dibagi per fase.
**Agent berhenti di akhir setiap fase** dan menunggu review sebelum lanjut.

Cara pakai:
1. Mulai sesi agent baru di root repo, branch `feat/acp-client`.
2. Tempel **Prompt utama** (bagian A), lalu **perintah fase** yang ingin dijalankan (bagian B).
3. Setelah agent melapor selesai, minta review (bagian C), lalu jalankan fase berikutnya, bisa di sesi yang sama atau sesi baru (Prompt utama ditempel ulang).

---

## A. Prompt utama (tempel di awal setiap sesi)

```text
Kamu adalah engineer pelaksana di repo ini (fork pribadi OpenCode (Rune), aplikasi desktop Rust di atas engine UI Rune).
Tugasmu mengeksekusi plan di docs/acp-plan.md (rev 2): integrasi Devin CLI lewat Agent Client Protocol (ACP)
memakai jembatan lokal yang menyajikan subset API HTTP/SSE OpenCode, sehingga app memperlakukan Devin sebagai server OpenCode biasa.

BACA DULU, seluruhnya, sebelum menulis apa pun:
- AGENTS.md dan ARCHITECTURE.md (aturan repo, mengikat)
- docs/acp-plan.md (plan; bagian 4 = kontrak, 5 = endpoint, 6 = state machine, 7 = fase)
- docs/acp-contract.md dan docs/acp-progress.md jika sudah ada (hasil fase sebelumnya)

ATURAN KERJA
1. Kerjakan HANYA fase yang diminta. Setelah selesai, tulis laporan dan BERHENTI. Jangan mulai fase berikutnya.
2. Plan adalah acuan. Jika kode nyata atau rekaman Fase 0 bertentangan dengan plan, ikuti kode/rekaman,
   lalu catat penyimpangannya (apa, kenapa, file:baris) di laporan. Jangan diam-diam mengubah desain.
   Penyimpangan besar (arsitektur, edit kode app di luar 4 edit di plan §3): berhenti dan tanya dulu.
3. Aturan repo yang wajib:
   - Tidak ada test otomatis apa pun (#[test], #[cfg(test)], tests/, mock, golden). Verifikasi dengan menjalankan app/jembatan.
   - Perilaku bermode = state machine eksplisit: satu `enum State` (varian membawa data yang valid saja),
     satu `step(&mut State, Event) -> Effects`; efek dijalankan pemanggil. Tidak ada state yang dikodekan dengan bool/Option/flag.
   - ≤ 800 baris per file .rs di crates/, features/, apps/desktop/. `#![forbid(unsafe_code)]` di crate baru.
   - Crate baru masuk `members` root Cargo.toml. Jangan ubah pin rev `anomalyco/rune`.
   - Plugin JS: CommonJS (require/module.exports), tanpa import/export ESM.
   - Tanpa tokio / async runtime. Pola: std::thread + mpsc + satu event loop pemilik state.
   - Jangan pakai SDK crate `agent-client-protocol` (async). Parsing ACP dengan serde_json::Value yang longgar.
   - Jangan tulis path pribadi (/Users/<nama>), hostname tailnet, session ID nyata, atau kredensial ke kode, dokumen yang di-commit, atau pesan commit.
     Di dokumen, samarkan: ID → `<session-id>`, path rumah → `~`.
4. Lingkungan:
   - Rust 1.99.1 via rustup Homebrew. Jika `cargo` tidak ditemukan: export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
   - Build cepat: cargo build --profile dev-fast -p opencode-desktop --no-default-features --features knobs
     (build penuh pertama ~11 menit; incremental jauh lebih cepat). Jalankan app: scripts/dev-fast.sh
   - Devin CLI: `devin` di PATH (v3000.16.x), sudah login. `devin acp` = agent ACP via stdio. Kuota Devin boleh dipakai untuk uji, secukupnya.
   - OpenCode CLI: `opencode` v2.3.x di PATH (untuk rekaman kontrak di Fase 0).
   - File sementara/skrip spike: di $TMPDIR/acp-work/, BUKAN di repo.
5. Git:
   - Kerja di branch feat/acp-client. Commit kecil dan bermakna, format: `feat(acp): …`, `docs(acp): …`, `chore(acp): …`.
   - JANGAN push, JANGAN merge, JANGAN rebase/force, JANGAN ubah branch lain.
   - Sebelum melapor: `scripts/guardrails.sh` harus lolos; untuk fase yang menyentuh Rust juga `scripts/clippy.sh` (nol warning baru).
6. Jujur: jika sesuatu belum jalan, gagal, atau dilewati, tulis apa adanya beserta output error. Jangan menyatakan selesai tanpa verifikasi.

LAPORAN AKHIR FASE (tambahkan sebagai bagian baru di docs/acp-progress.md, commit, lalu tampilkan juga di chat):
## Fase N — <tanggal>
- Status: selesai / sebagian / terblokir
- Yang dikerjakan (daftar commit: hash + judul)
- File baru / diubah (path)
- Verifikasi: perintah yang dijalankan + hasil (guardrails, clippy, build, skenario manual + hasilnya)
- Penyimpangan dari plan (apa, kenapa, bukti file:baris)
- Masalah terbuka / risiko baru
- Pertanyaan untuk reviewer
- Saran untuk fase berikutnya
```

---

## B. Perintah per fase

### Fase 0 — Spike & verifikasi kontrak (tanpa kode produk)

```text
Jalankan FASE 0 dari docs/acp-plan.md §7. Tidak ada kode produk di repo pada fase ini; skrip spike di $TMPDIR/acp-work/.

Tugas:
1. Proxy pencatat: tulis proxy HTTP kecil (Bun/TS atau Node) yang meneruskan ke `opencode serve` lokal
   (password via OPENCODE_SERVER_PASSWORD atau yang setara; cek `opencode serve --help`) dan mencatat setiap
   request/response termasuk stream SSE /api/event. Tambahkan proxy itu sebagai server di app (Settings › Servers,
   URL + password), lalu lakukan: buka Home, tambah proyek lewat pemilih folder, buat session, kirim prompt yang
   memicu tool baca + edit file + permission, Stop di tengah, kirim susulan saat sibuk, tutup & buka ulang session.
2. Dari rekaman, susun daftar endpoint yang BENAR-BENAR dipanggil (method, path, query, status yang diharapkan,
   bentuk body/response minimal) dan urutan saat boot. Bandingkan dengan plan §5; tandai mana wajib, mana cukup stub.
3. Rekam contoh nyata (disamarkan) amplop SSE dan event: server.connected, heartbeat, session.prompted,
   session.step.*, session.text.*, session.reasoning.*, session.tool.*, permission.asked/replied,
   session.execution.*, session.inbox.*, serta respons GET /api/session/:id/message (satu halaman) dan /api/project, /api/location, /api/fs/list.
4. Skrip ACP ke `devin acp` (JSON-RPC stdio): initialize (fs/terminal false), session/new di folder uji sementara,
   satu session/prompt yang memicu baca file, edit file (agar muncul diff) dan permission. Rekam: semua session/update
   (terutama tool_call/tool_call_update: kind, rawInput, content diff, locations), request_permission (options + kind),
   usage_update (bentuk & satuan cost), stopReason, notifikasi/request `_cognition.ai/*`. Lalu session/list (bentuk,
   nextCursor, format sessionId: apakah mengandung "/"?) dan session/load (urutan replay vs respons, ukur durasinya).
   Uji juga session/cancel di tengah turn.
5. Spike alias exe: pastikan pemahaman alur `resolve_program` di apps/desktop/src/plugin_host/services/process.rs
   dan titik `run_native` di apps/desktop/src/lib.rs (cukup baca + catat; tidak perlu mengubah kode).

Keluaran (di repo, di-commit):
- docs/acp-contract.md: kontrak final yang menjadi acuan Fase 1–3: tabel endpoint (wajib/stub + bentuk minimal),
  urutan boot, contoh payload SSE dan halaman pesan, contoh payload Devin, pemetaan final ACP→OpenCode
  (koreksi atas plan §4 bila ada), durasi session/load, dan daftar keputusan yang perlu reviewer.
- Laporan Fase 0 di docs/acp-progress.md.
Payload disamarkan (lihat aturan 3). Lalu BERHENTI.
```

### Fase 1 — Jembatan minimal (chat teks)

```text
Jalankan FASE 1 dari docs/acp-plan.md §7, mengikuti docs/acp-contract.md sebagai kontrak.

Ruang lingkup:
- crates/acp-bridge (modul client, http, sse, store, translate, routes) + entri di root Cargo.toml members.
- Edit app: cabang `--acp-bridge` di run_native (apps/desktop/src/lib.rs) sebelum storage/single-instance;
  dependensi acp-bridge di apps/desktop/Cargo.toml hanya untuk cfg(not(target_arch = "wasm32")).
  (Alias exe di resolve_program ditunda ke Fase 3.)
- Jembatan: bind 127.0.0.1 port 0, cetak {"port":N} ke stdout; Basic auth (password dari argumen/env);
  SSE dengan server.connected ≤2 s, heartbeat ≤15 s, amplop {id,type,created,location?,data};
  endpoint boot sesuai kontrak (info, project, location, fs/list, agent, model, provider, config, session create/list/get,
  message paging, view, active, inbox kosong, permission/form GET kosong) + stub aman;
  POST prompt membalas {data:{id}} segera lalu session/prompt; peta ID ses_… ↔ ACP persisten di disk;
  teks + reasoning streaming dengan aturan "tulis store dulu, baru siarkan"; stopReason → step.ended/execution.*.
- State machine (plan §6): proses agent, korelasi JSON-RPC, turn, blok streaming, pelanggan SSE, server HTTP.
- Request agent→client yang tidak didukung dibalas -32601; notifikasi tak dikenal diabaikan.

Verifikasi:
- Jalankan jembatan manual: target/dev-fast/opencode-desktop --acp-bridge -- devin acp
  (sesuaikan argumen dengan desainmu, dokumentasikan), tambahkan sebagai server di app (URL + password),
  tambah proyek, buat session, tanya-jawab 2–3 giliran. Ambil tangkapan layar (--snap atau screenshot) bila bisa.
- Tutup app/jembatan: pastikan tidak ada `devin acp` tersisa (pgrep -fl "devin acp").
- guardrails.sh + clippy.sh lolos.
Laporan Fase 1, lalu BERHENTI.
```

### Fase 2 — Tool, diff, plan, permission, stop, antrean

```text
Jalankan FASE 2 dari docs/acp-plan.md §7 (kontrak: docs/acp-contract.md, pemetaan: plan §4.3–§4.5).

Ruang lingkup:
- tool_call/tool_call_update → session.tool.* dengan pemetaan kind → nama tool OpenCode dan input (plan §4.4);
  edit satu diff → `edit{filePath,oldString,newString}`; file baru → `write`; banyak diff → `patch` + metadata.files
  (lima field wajib, termasuk generator unified diff kecil tanpa dependensi baru kecuali benar-benar perlu — jelaskan).
- plan → todowrite (called + success sekaligus).
- session/request_permission → permission.asked; reply → optionId berdasarkan kind (dengan fallback);
  permission.replied dikirim saat dibalas/dibatalkan/turn berakhir; GET …/permission otoritatif.
- interrupt → session/cancel; tool terbuka → failed; permission tertunda → cancelled + replied; {interrupted:true}.
- Antrean prompt saat sibuk (delivery queue/steer) + endpoint inbox sesuai kontrak; state machine antrean, tool call, permission.
- usage_update → session.usage.updated (cost angka), session_info_update → session.renamed.

Verifikasi manual (catat hasil tiap skenario): Devin membaca file (judul tool benar), mengedit file (kartu diff tampil),
membuat file baru, izin diterima, izin ditolak, Stop di tengah tool, kirim susulan saat sibuk (antre lalu terkirim),
daftar todo muncul. guardrails.sh + clippy.sh lolos. Laporan Fase 2, lalu BERHENTI.
```

### Fase 3 — Session, plugin, auth, cleanup

```text
Jalankan FASE 3 dari docs/acp-plan.md §7.

Ruang lingkup:
- session/list dengan paginasi (nextCursor), updatedAt → ms, bentuk SessionInfo; session/load dengan replay hanya ke store
  (tidak disiarkan) dan time.created sintetis monoton; tangani durasi load sesuai temuan Fase 0.
- Alias program "opencode-desktop" → std::env::current_exe() di resolve_program (apps/desktop/src/plugin_host/services/process.rs).
- plugins/acp/ (CommonJS, plugin.toml, locales en minimal + cek tables-check): AddServerSource "Agents (ACP)",
  entri preset Devin, spawn jembatan dengan keepStdin, baca port dari stdout, cek /api/info, status ready/auth/failed,
  connect(id) untuk login (endpoint privat jembatan /acp/status, /acp/authenticate → ACP authenticate "devin-browser"),
  state machine entri seperti plugins/wsl/machine.js.
- Jembatan keluar saat stdin EOF atau parent hilang, dan mematikan grup proses agent.

Verifikasi manual: Devin muncul otomatis di daftar server tanpa input manual; sidebar menampilkan session lama;
membuka session lama menampilkan riwayat; status login tampil (uji dengan `devin auth logout` lalu login lagi lewat app);
quit normal dan force-quit app → `pgrep -fl "devin acp"` dan `pgrep -fl acp-bridge` kosong.
guardrails.sh + clippy.sh lolos. Laporan Fase 3, lalu BERHENTI.
```

### Fase 2.5 (opsional) — Review changes & file viewer

```text
Jalankan FASE 2.5 dari docs/acp-plan.md §7: endpoint vcs/* dan fs/read di jembatan (layani dari disk/git, atau proxy ke
`opencode serve` lokal — pilih, jelaskan alasannya). Verifikasi: setelah Devin mengedit file, panel Review menampilkan
perubahan dan file viewer membuka file. guardrails.sh + clippy.sh lolos. Laporan, lalu BERHENTI.
```

---

## C. Permintaan review (ke reviewer)

Setelah agent melapor, kirim ke reviewer (Claude di OpenCode):

```text
Review hasil Fase N integrasi ACP di branch feat/acp-client: baca laporan Fase N di docs/acp-progress.md,
diff commit fase itu terhadap plan (docs/acp-plan.md) dan kontrak (docs/acp-contract.md), cek aturan AGENTS.md,
jalankan guardrails/clippy/build, dan uji skenario verifikasi fase itu. Beri verdict lanjut/perbaiki dan daftar temuan.
```

Bila ada temuan, teruskan daftar temuan itu ke agent pelaksana dengan perintah:

```text
Perbaiki temuan review Fase N berikut, tanpa memperluas ruang lingkup. Setelah selesai, perbarui laporan Fase N
di docs/acp-progress.md (bagian "Perbaikan setelah review") dan BERHENTI.
<tempel temuan>
```