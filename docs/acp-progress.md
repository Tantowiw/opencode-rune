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
