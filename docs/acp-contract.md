# Kontrak jembatan ACP → API OpenCode (hasil Fase 0)

Status: **Fase 0 direview (LANJUT DENGAN PERUBAHAN), keputusan R1–R11 dan koreksi review sudah dimasukkan** · Branch: `feat/acp-client` · Acuan Fase 1–3 bersama `docs/acp-plan.md` (rev 2).
Bila dokumen ini bertentangan dengan plan, dokumen ini yang berlaku (bagian 1 merangkum koreksinya).

Semua payload di bawah adalah rekaman nyata yang disamarkan: direktori proyek uji → `<proj>`, folder sementara → `<tmp>`,
folder rumah → `~`, ID session/pesan/izin/event → `ses_<n>` / `msg_<n>` / `per_<n>` / `evt_<n>`, hash proyek → `<project-hash>`.
Teks panjang dipotong (`…`).

## 0. Cara rekaman

- **Server:** `opencode serve` v2.3.2 lokal (password lewat `OPENCODE_SERVER_PASSWORD`), model gratis "Seaglass Alpha Free",
  proyek uji git kecil dengan `opencode.json` `{"permission":{"edit":"ask","bash":"ask"}}` supaya izin muncul.
- **Proxy pencatat** (Bun, di `$TMPDIR/acp-work/`, tidak di-commit): meneruskan setiap request ke server dan mencatat
  request/response serta setiap potongan SSE `/api/event` sebagai JSONL.
- **App:** `target/dev-fast/opencode-desktop` dijalankan dalam **mode Drive** (`OPENCODE_DRIVE`, `crates/rune-drive`,
  `apps/desktop/src/workspace/lifecycle/launch/drive.rs`) dengan `--server <proxy>`, `--directory <proj>` dan `RUNE_DIRS_ROOT`
  terpisah. Mode ini menjalankan app tanpa jendela dan menyajikan protokol simulasi lewat WebSocket (`ui.snapshot`, `ui.click`,
  `ui.type`, `ui.enter`, `ui.captureImage`), jadi skenario UI bisa dijalankan dari skrip dan ditangkap layarnya.
  **Mode ini juga dipakai untuk verifikasi Fase 1–3** (lihat bagian 10).
- **Skenario:** boot → session baru di proyek → prompt (baca + edit + tulis file, 2 izin edit, keduanya *Allow once*) →
  prompt shell (izin *Deny*) → prompt panjang + susulan saat sibuk (steer) → Stop sebelum ada output → Stop di tengah stream →
  Home → buka session dari daftar → restart app → buka session lama lagi. Ditambah `curl` langsung untuk izin tertunda,
  antrean `delivery:"queue"` dan `/api/fs/list`.
- **Devin:** skrip JSON-RPC stdio ke `devin acp` (v3000.16.11): initialize, session/new, prompt baca+edit+tulis, izin
  allow/reject, plan, cancel, cancel dengan izin tertunda, session/list, session/load.

## 1. Koreksi atas plan (rev 2)

| # | Plan bilang | Rekaman menunjukkan | Dampak |
|---|---|---|---|
| K1 | `session.prompted` saat prompt diterima (§4.3) | Server 2.3.2 **tidak** mengirim `session.prompted`. Pesan user masuk ke transkrip lewat **`session.inbox.delivered`**, yang mengambil item yang sebelumnya diterima lewat `session.inbox.enqueued` (`features/inbox/src/queue/mod.rs:529-538`); item tanpa `delivery` dibuang (`crates/opencode-kit/src/model/inbox.rs:62`) | Wajib: `enqueued` dengan `item:{type:"user", payload, delivery}` (`delivery` **selalu** ada) → `execution.started` → `delivered` → `step.started` (disintesis jembatan). Balasan prompt `{data: InboxItem}` dengan `data.id` = id klien. Pesan user juga ada di halaman pesan. *(dikoreksi review)* |
| K2 | `server.heartbeat` tiap ≤15 s (§4.1) | Server mengirim **komentar SSE** `: heartbeat` segera setelah `server.connected` lalu tiap 15 s. `server.connected` tanpa `created`. App menerima keduanya (`crates/opencode-kit/src/client/sse.rs:93-100`) | Jembatan kirim `: heartbeat\n\n` |
| K3 | `id` event "unik monoton" | `id` adalah **string** `evt_…` (app membaca `v["id"].as_str()`, `sse.rs:102`) | Pakai `evt_` + format id menaik (bagian 7) |
| K4 | Nama tool `bash`, input `filePath` (§4.4) | API v2 memakai nama **`shell`** (input `command`, `timeout`) dan kunci **`path`** untuk read/write/edit. App menerima `bash`/`filePath` juga (`parse.rs:44-50`, `session-view/src/activity/rules.rs:43-52`) | Pakai nama/kunci v2 |
| K5 | Satu prompt turn = satu langkah asisten | Server membuat **satu pesan asisten per langkah LLM** (giliran 1: 3 pesan asisten), dan **pesan `idle`** (`{type:"idle", outcome}`) setelah tiap eksekusi | Satu langkah per turn tetap boleh (ACP tidak memberi batas langkah), tapi jembatan **wajib** menambah pesan `idle` di halaman pesan. Lihat keputusan R2 |
| K6 | Interrupt: `step.ended` → `execution.interrupted` (§4.3) | Interrupt: `session.step.failed` (`error:{type:"aborted",message:"Step interrupted"}`) → `session.execution.interrupted` (`reason:"user"`) | Ikuti rekaman |
| K7 | Stop hanya `interrupt` | Stop **sebelum ada output** juga memanggil `POST /api/experimental/session/:id/wait`, `POST …/revert/stage {messageID,files:false}`, `POST …/revert/commit` (prompt dikembalikan ke composer) | `wait`, `revert/stage`, `revert/commit` naik dari stub ke wajib-minimal (bagian 3) |
| K8 | Diff ACP: `oldText` ada / null (§4.4) | Devin: `content[].diff.oldText`/`newText` berisi **seluruh isi file** sebelum/sesudah; potongan edit ada di `rawInput.old_string`/`new_string`; file baru: `oldText` **tidak ada** (bukan null). Nama alat asli di `_meta["cognition.ai/inferenceToolName"]` (`read`, `edit`, `write`, `exec`, `todo_write`) | Pemetaan bagian 8.3 |
| K9 | `usage_update` punya `cost.amount` | Devin `usage_update` = `{used, size}` (token konteks) + `_meta` input/output tokens; **tidak ada biaya** | `cost: 0`; token dari respons `session/prompt` (`usage`) |
| K10 | Izin: `optionId` dari kind, fallback `reject_always` | Opsi Devin: `allow_once`, `allow_session`/`allow_always`/`allow_always_global`/`switch_bypass` (semua kind `allow_always`), `reject_once`. Request izin hanya membawa `toolCallId` + `_meta` (tanpa title/kind/rawInput) | "Allow always" → opsi pertama ber-kind `allow_always` (= `allow_session`); `action`/`resources` diambil dari tool_call yang sudah tersimpan |
| K11 | Edit file dengan izin dari dock | Mode bawaan Devin **`accept-edits`**: edit/tulis file **tidak pernah** minta izin; yang minta izin adalah perintah shell (kecuali yang dianggap aman, mis. `echo`, `ls`) | Skenario uji izin Fase 2 memakai perintah shell (mis. `touch`) |
| K12 | Tolak izin → turn berhenti | OpenCode: tolak → turn **interrupted**. Devin: tolak → tool `failed` ("Tool execution was rejected…"), turn **lanjut** sampai `end_turn` | Ikuti Devin (perilaku agent apa adanya) |
| K13 | ID session lama = `sessionId` ACP apa adanya (§4.2) | `sessionId` Devin berupa slug dua kata (`<kata-sifat>-<kata-benda>`), tanpa `/`, **tanpa awalan `ses_`**. Beberapa fitur app mengandalkan `ses_` (pencarian Home `features/workspace-tools/src/home_search.rs:360-365`, indeks switcher `features/switcher/src/session_index.rs:17-27`, mention `features/mentions/src/lib.rs:550-555`, kunci tab `apps/desktop/src/shell/tabs/mod.rs:161`) | **Semua** session ACP (termasuk dari `session/list`) diberi ID `ses_…` sintetis di peta ID persisten. Lihat keputusan R1 |
| K14 | `session/load` dulu lalu baca store | Replay `session/load` Devin **kehilangan diff dan input edit/tulis** (diff `newText:""`, `rawInput` hanya `file_path`), dan `plan` muncul sebagai `tool_call` `todo_write`, bukan update `plan` | Jembatan **menyimpan transkripnya sendiri di disk** untuk session yang ia jalankan; replay hanya untuk session yang belum pernah dilihat jembatan. Lihat keputusan R3 |
| K15 | Boot cukup membaca session yang dibuka | Saat boot app **mem-prefetch** `GET /api/session/:id/message?limit=12&order=desc` untuk **6** session terbaru (WARM), tanpa header `X-OpenCode-Capabilities` | Prefetch atas session yang belum dimuat dibalas **503 tanpa efek samping** (tidak memicu `session/load`), bagian 9.6 *(dikoreksi review)* |
| K16 | `…/view`, `…/agent`, `…/model`, `/api/session/:id/message/:id`, `/api/fs/list` dipanggil | Tidak terlihat di rekaman (`--server` lokal memakai dialog folder native; agent/model tidak diganti) | Tetap diimplementasikan murah sesuai plan (bentuk di bagian 3), diverifikasi di Fase 1 |
| K17 | — | Beberapa respons berbentuk **array polos** (`/api/project`, `/api/config`, `/api/worktree`), lainnya `{data}` atau `{location, data}` | Ikuti bentuk per endpoint di bagian 3 persis |

## 2. Koneksi dan SSE

- **Auth:** `Authorization: Basic base64("opencode:<password>")`; tanpa/salah → `401`.
- **`GET /api/info`** dipanggil berkala (±10 s) sebagai cek hidup. Bentuk:
  `{"version":"2.3.2","pid":N,"hostname":"…","urls":["http://127.0.0.1:N"],"paths":{"tmp":"…"},"capabilities":{"persistentPty":true}}`.
  Untuk jembatan: `capabilities: {"persistentPty": true}` sejak Fase 5 (§15).
- **`GET /api/event`** (global, tanpa query). Header respons server:
  `content-type: text/event-stream`, `cache-control: no-cache, no-transform`, `x-accel-buffering: no`, `connection: keep-alive`.
- **Format kawat:** hanya baris `data:`; tiap frame diakhiri baris kosong. Tidak ada `event:`/`id:` SSE.
  ```text
  data: {"id":"evt_<1>","type":"server.connected","data":{}}

  : heartbeat

  data: {"id":"evt_<2>","created":1796352794707,"type":"session.created","location":{"directory":"<proj>"},"data":{…},"durable":{"aggregateID":"ses_<1>","seq":0,"version":1}}
  ```
- **Amplop:** `{id, created, type, location?, data, durable?, metadata?}`. App hanya membaca `id`, `type`, `created`, `location`, `data`
  (`sse.rs:94-121`); `durable`/`metadata` boleh dihilangkan. `location` dikirim untuk event yang menyangkut direktori
  (hampir semua `session.*`); `session.execution.*` dan `session.usage.updated` tidak membawanya.
- **Heartbeat:** komentar `: heartbeat` segera setelah `server.connected`, lalu tiap 15 s (terukur 15 001–15 036 ms).
- **Reconnect:** tidak ada replay; app menyinkronkan ulang lewat GET.
- **Keep-alive HTTP:** koneksi idle ditahan ≥ 5 s (jembatan: 30 s), atau respons membawa `Connection: close`.
- **Kesiapan:** `/api/info` dijawab segera setelah bind (tidak menunggu agent). Operasi session (`POST /api/session`,
  `POST …/prompt`, `GET /api/session`) menunggu agent Ready (`initialize` ±2,1 s); batas create/prompt 15 s.
- **Keamanan jembatan:** bind `127.0.0.1` port 0, cetak `{"port":N}` ke stdout; password lewat env atau stdin (bukan argv);
  Basic auth di **semua** rute termasuk `/api/info`; `Host` selain `127.0.0.1:<port>`/`localhost:<port>` ditolak; tanpa header CORS.

## 3. Endpoint

Kolom "Kelas": **W** = wajib, bentuk harus tepat; **M** = wajib-minimal (balas bentuk kosong yang benar); **S** = stub aman
(boleh kosong/404, diverifikasi di Fase 1); **—** = tidak dipanggil di rekaman. `{L}` = query `location[directory]=<dir>`.

### 3.1 Dipanggil saat boot (urutan nyata, ms relatif)

```text
  0  GET /api/info
400  GET /api/session?parentID=null&archived=false&order=desc&limit=500
400  GET /api/model · /api/provider · /api/agent · /api/session/active · /api/project · /api/config   (paralel)
425  POST /api/rpc/experimental.browser/state{L}        → 400 dari server asli
425  GET /api/experimental/automation
440  GET /api/location                                  (tanpa query: direktori bawaan server)
3020 GET /api/event                                     (SSE dibuka setelah bacaan pertama)
3020 GET /api/worktree?projectID=…  (per proyek) · GET /api/provider{L} · /api/model{L} · /api/command{L}
     GET /api/agent{L} · /api/location{L} · /api/config{L} · /api/experimental/usage/limits{L} · /api/vcs{L}
     GET /api/session/:id/message?limit=12&order=desc   (prefetch ±5 session terbaru)
     GET /api/experimental/client-mcp{L}&name=rune      (upgrade WebSocket, 101)
     GET /api/experimental/flag{L}                       → 404 dari server asli
```
Gerbang boot: `/api/project` (`apps/desktop/src/workspace/lifecycle/launch/boot.rs:258-266`, `FIRST_READS`).

### 3.2 Tabel

| Kelas | Method + path | Query | Respons (bentuk minimal) |
|---|---|---|---|
| W | `GET /api/info` | — | lihat bagian 2 |
| W | `GET /api/event` | — | SSE, bagian 2 |
| W | `GET /api/project` | — | **array** `[{id, canonical, vcs?, icon?:{url}, time:{created,updated,active}, sandboxes:[]}]` |
| W | `GET /api/location` | `{L}` opsional | `{directory, project:{id, directory, canonical}}` |
| W | `GET /api/session` | `parentID=null&archived=false&order=desc&limit=500`; `parentID=<sid>&order=desc&limit=200` (anak → `data:[]`); `cursor=` | `{data:[SessionInfo], cursor:{previous?, next?}}` |
| W | `POST /api/session` | — | body `{id:"ses_…", location:{directory}, agent, model:{id,providerID}}` → `{data: SessionInfo}` |
| W | `GET /api/session/:id` | — | `{data: SessionInfo}` dari **rekaman yang sama** dengan list (menimpa entri list); 404 bila tidak dikenal |
| W | `GET /api/session/:id/message/:msg` | — | `{data: Message}` atau 404 (`features/inbox/src/send_failed/receipt.rs:15-25`) |
| M | `POST /api/session/:id/view` | — | body `{idle}` → simpan `time.viewed = idle` → 204 |
| M | `POST /api/session/:id/background` | — | 204 |
| W | `GET /api/session/active` | — | `{data:{"<sid>":{type:"running"}}}`; kosong `{data:{}}` |
| W | `GET /api/session/:id/message` | `limit=12&order=desc`, lalu `limit=68&cursor=<opaque>` | `{data:[Message…] (terbaru dulu), cursor:{previous, next}}`; halaman terakhir boleh tanpa `next` (app berhenti bila `data.len() < limit`); `cursor=` yang tidak dikenal/habis → halaman kosong. **Session belum dimuat:** lihat 9.6 (503 / tahan ≤ 25 s) |
| W | `POST /api/session/:id/prompt` | — | body `{text, id:"msg_…", metadata?:{agent,model}, delivery?:"steer"/"queue", files?}` → **segera** `{data: InboxItem}` (bagian 4.3) |
| W | `POST /api/session/:id/interrupt` | `resume=true` | body `{}` → `{interrupted:true}` |
| W | `GET /api/session/:id/permission` | — | `{data:[PermissionRequest]}` (bagian 4.4) |
| W | `POST /api/session/:id/permission/:per/reply` | — | body `{decision:"once"\|"always"\|"reject"}` → **204** |
| W | `GET /api/session/:id/inbox` | — | `{data:[InboxItem]}` |
| W | `GET /api/agent` | `{L}` opsional | `{location:{directory}, data:[{id, name, description, mode:"primary", hidden:false, permissions:[], request:{settings:{},headers:{},body:{}}}]}` |
| W | `GET /api/model` | `{L}` opsional | `{location, data:[{id, modelID, providerID, type:"chat", name, capabilities:{tools:true,input:["text","image"],output:["text"]}, variants:[], status:"active", enabled:true, limit:{context, output}, cost:[{input:0,output:0,cache:{read:0,write:0}}], time:{released}}]}` |
| W | `GET /api/provider` | `{L}` opsional | `{location, data:[{id, integrationID, name, activation:"enabled", package, settings:{}}]}` |
| W | `GET /api/config` | `{L}` opsional | **array** `[{type:"document", path, info:{…}}]`; jembatan: `[]` |
| M | `GET /api/session/:id/form` | — | `{data:[]}` |
| M | `GET /api/form` | `{L}` | `{location, data:[]}` |
| M | `GET /api/command` | `{L}` | `{location, data:[]}` (opsional: perintah dari `available_commands_update`) |
| M | `GET /api/worktree` | `projectID` | **array** `[]` |
| M | `POST /api/worktree/refresh` | — | body `{projectID}` → 204 |
| M | `GET /api/vcs` | `{L}` | `{location, data:{branch:{}}}` (Fase 2.5 mengisi) |
| M | `GET /api/shell` | `{L}` | `{location, data:[]}` |
| M | `GET /api/mcp` | — | `{location, data:[]}` |
| M | `GET /api/fs/find` | `{L}&query&type=file&limit=200` | `{location, data:[{path (relatif), type:"file"}]}` (dipakai saat membuka session: mencari file yang disebut) |
| Fase 3 | `GET /api/fs/list` | `{L}&path=<abs>` atau `path=<abs>` | `{location:{directory}, data:[{path, type:"directory"\|"file"}]}`; `path` relatif ke `location.directory`, direktori diakhiri `/` (pemilih folder plugin, `features/projects/src/remote_picker/mod.rs:366-388`) |
| M | `GET /api/experimental/automation` | — | `{data:[]}` |
| M | `GET /api/experimental/job` | `sessionID&status=running&descendants=true` | `{data:[]}` |
| M | `GET /api/experimental/usage/limits` | `{L}` | `{location, data:null}` |
| M | `POST /api/rpc/opencode.goal/get` | `{L}` | body `{input:{sessionID}}` → `{output:null}` |
| M | `POST /api/experimental/session/:id/wait` | — | 204 setelah turn Idle (dipanggil Stop) |
| M | `POST /api/session/:id/revert/stage` | — | body `{messageID, files:false}` → `{data:{messageID, snapshot:"", files:[]}}` + event `session.revert.staged` |
| M | `POST /api/session/:id/revert/commit` | — | 204 + event `session.revert.committed {to}`; jembatan membuang pesan ≥ `messageID` dari store (session ACP sendiri tidak bisa di-rewind; lihat R4) |
| S | `GET /api/experimental/flag` | `{L}` | 404 (server asli juga 404) |
| S | `POST /api/rpc/experimental.browser/state`, `/attach` | `{L}` | 400/404 (server asli membalas 400 untuk `state` tanpa session) |
| S | `GET /api/experimental/client-mcp` | `{L}&name=rune` | 404 (WebSocket; tanpa hub MCP klien) |
| — | `…/agent`, `…/model`, `PATCH/DELETE /api/session/:id`, `DELETE/PATCH …/inbox/:id` | — | Tidak terlihat; implementasi sesuai plan §5 (2xx/bentuk `{data}`) |

`SessionInfo` (dari `GET /api/session`, yang dibaca app: `crates/opencode-kit/src/model/parse.rs:17-38`):
```json
{"id":"ses_<1>","projectID":"<project-hash>","agent":"build",
 "model":{"id":"seaglass-alpha-free","providerID":"opencode","variant":"default"},
 "cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},
 "outcome":"succeeded",
 "time":{"created":1796352794707,"updated":1796352794707,"busy":0,"idle":0,"viewed":0},
 "title":"greet() f-string in hello.py","location":{"directory":"<proj>"}}
```
(`time.busy/idle/viewed/archived`, `parentID`, `outcome`, `revert`, `metadata`, `permissions` opsional.)

## 4. Model data

### 4.1 Halaman pesan (`GET …/message?limit=12&order=desc`, dipotong)

```json
{"data":[
  {"id":"msg_<1>","time":{"created":1796352975318},"type":"idle","outcome":"interrupted"},
  {"id":"msg_<2>","type":"assistant","agent":"build",
   "model":{"id":"seaglass-alpha-free","providerID":"opencode","variant":"default"},
   "time":{"created":1796352954641,"firstToken":1796352956935,"streamed":1796352975310,"completed":1796352975316},
   "content":[
     {"type":"reasoning","text":"The user wants a very long …","time":{"created":1796352956937,"completed":1796352975309}},
     {"type":"text","text":"**The History of Operating Systems** …"}],
   "snapshot":{"start":"…","end":"…","files":[]},
   "finish":"error","error":{"type":"aborted","message":"Step interrupted"}},
  {"id":"msg_<3>","time":{"created":1796352954635},"type":"user",
   "text":"Write a very long 2000-word essay about the history of operating systems. No tools."},
  {"id":"msg_<4>","time":{"created":1796352920365},"type":"idle","outcome":"succeeded"},
  {"id":"msg_<5>","type":"assistant", …,
   "content":[{"type":"reasoning",…},{"type":"text","text":"Four"}],
   "finish":"stop","rawFinish":"stop","cost":0,
   "tokens":{"input":277,"output":3,"reasoning":62,"cache":{"read":31744,"write":0}}}
 ],
 "cursor":{"previous":"<opaque>","next":"<opaque>"}}
```
Bagian tool di `content[]`:
```json
{"type":"tool","id":"call_<1>","name":"edit","executed":false,
 "state":{"status":"completed",
   "input":{"path":"hello.py","oldString":"    return \"Hello, \" + name","newString":"    return f\"Hello, {name}\""},
   "content":[{"type":"text","text":"Edited hello.py (1 replacement)"}],
   "metadata":{"files":[{"file":"hello.py","patch":"Index: hello.py\n===…\n--- hello.py\n+++ hello.py\n@@ -1,4 +1,4 @@\n def greet(name):\n-    return \"Hello, \" + name\n+    return f\"Hello, {name}\"\n \n print(greet(\"world\"))\n","status":"modified","additions":1,"deletions":1}],"truncated":false}},
 "time":{"created":1796352800232,"ran":1796352800238,"completed":1796352832393}}
{"type":"tool","id":"call_<2>","name":"write","executed":false,
 "state":{"status":"completed","input":{"path":"notes.txt","content":"done"},
   "content":[{"type":"text","text":"Created file successfully: notes.txt"}],"metadata":{"truncated":false}}, "time":{…}}
{"type":"tool","id":"call_<3>","name":"shell","executed":false,
 "state":{"status":"error","input":{"command":"sleep 20 && echo hi","timeout":60000},
   "error":{"type":"aborted","message":"The user declined this tool call"}}, "time":{…}}
```
- `state.status`: `pending` / `running` / `completed` / `error` (`parse.rs:62-69`).
- `metadata.files[]`: kelima field `file`, `patch`, `additions`, `deletions`, `status` (`added`/`modified`/`deleted`) wajib
  (`crates/session-view/src/tools/files.rs:158-170`). Untuk `edit` tanpa `metadata.files`, kartu dihitung dari
  `oldString`/`newString`; `write` dari `content` (`files.rs:135-156`).
- `finish`: `stop`, `tool-calls`, `error`. `idle.outcome`: `succeeded`, `interrupted`, `failed`.
- **Urutan:** app mengurutkan halaman menurut `time.created`, lalu `id` (`crates/opencode-kit/src/model/parse.rs:188-200`).
  Pesan user yang di-steer/antre memakai id kirimannya tetapi `time.created` = **waktu terkirim**, jadi jatuh setelah kerja
  yang ditunggunya. ID juga dibandingkan sebagai string untuk batas revert (`transcript.rs:170-173`): jembatan membuat
  `msg_…` dengan format `Identifier.ascending` yang sama dengan app (`crates/opencode-kit/src/client/ids.rs:3-60`).
- Pesan `idle` diparse sebagai notice (`crates/opencode-kit/src/model/notice.rs:180`).

### 4.2 Pesan user

`{"id":"msg_<id dari klien>","time":{"created":…},"type":"user","text":"…","metadata":{"agent":"build","model":{…}}}`
(`files` untuk lampiran, opsional).

### 4.3 InboxItem (respons prompt dan `GET …/inbox`)

```json
{"id":"msg_<id klien>","sessionID":"ses_<1>","time":{"created":1796353172053},"type":"user",
 "payload":{"text":"Then say ok.","metadata":{…}},"delivery":"queue"}
```
`delivery` default `"steer"` bila body tidak menyebutnya. `GET …/inbox` hanya berisi item yang **belum terkirim**
(steer/queue yang menunggu); item hilang setelah `session.inbox.delivered`.

### 4.4 PermissionRequest (`GET …/permission` dan `permission.asked`)

```json
{"id":"per_<1>","sessionID":"ses_<1>","action":"shell","resources":["echo hello-spike"],"save":["echo *"],
 "source":{"type":"tool","messageID":"msg_<1>","id":"call_<1>"}}
{"id":"per_<2>","sessionID":"ses_<1>","action":"edit","resources":["hello.py"],"save":["*"],
 "metadata":{"files":[{"file":"hello.py","patch":"…","status":"modified","additions":1,"deletions":1}]},
 "source":{"type":"tool","messageID":"msg_<3>","id":"call_<2>"}}
```
Dock menampilkan "Allow always" hanya bila ada `save` (plan §4.3). Balasan `reject` di OpenCode menutup turn (K12).

## 5. Urutan event per skenario (dari `/api/event`)

`×n` = event berulang. Event non-session (`mcp.*`, `command.updated`, `project.updated`, `vcs.branch.updated`, …) diabaikan.

**Session baru + prompt dengan tool dan 2 izin (1 eksekusi, 3 langkah):**
```text
session.created → session.permissions → session.inbox.enqueued → session.execution.started → session.instructions.updated
→ session.inbox.delivered
→ session.step.started → session.step.first-token → session.reasoning.started → session.reasoning.delta ×3
  → session.tool.input.started(read) → session.reasoning.ended → session.tool.input.ended → session.tool.called
  → session.step.streamed → session.tool.success → session.step.ended → session.usage.updated
→ session.step.started → … → session.tool.input.started(edit) → session.tool.input.started(write) → … → session.tool.called ×2
  → session.step.streamed → permission.asked ×2 → session.usage.updated → session.renamed
  → permission.replied → session.tool.success → permission.replied → session.tool.success → session.step.ended → session.usage.updated
→ session.step.started → … → session.text.started → session.text.delta … → session.text.ended → session.step.streamed
  → session.step.ended → session.usage.updated
→ session.execution.succeeded
```
**Izin ditolak (OpenCode):** `… permission.asked → permission.replied → session.tool.failed → session.step.failed →
session.usage.updated → session.execution.interrupted(reason:"shutdown")`.

**Susulan saat sibuk (steer):** `session.inbox.enqueued(delivery:"steer")` datang di tengah stream; setelah
`session.step.ended` langkah berjalan → `session.inbox.delivered` → `session.step.started` (langkah baru, **tanpa**
`execution.started` baru) → … → `session.execution.succeeded`. Composer menampilkan "Pending" sampai terkirim.

**Stop di tengah stream:** `POST …/interrupt?resume=true` → `session.reasoning.ended`/`session.text.ended` →
`session.step.streamed → session.step.failed(error.type:"aborted") → session.execution.interrupted(reason:"user")`.

**Stop sebelum ada output:** seperti di atas, lalu app memanggil `wait`, `revert/stage`, `revert/commit` →
`session.revert.staged → session.revert.committed`; pesan user hilang dari timeline dan teksnya kembali ke composer.

## 6. Contoh payload event (dipotong, `durable` dihapus)

```json
{"id":"evt_<2>","created":1796352794707,"type":"session.created","location":{"directory":"<proj>"},"data":{"sessionID":"ses_<1>","projectID":"<project-hash>","location":{"directory":"<proj>"},"agent":"build","model":{"id":"seaglass-alpha-free","providerID":"opencode"}}}
{"id":"evt_<4>","created":1796352794747,"type":"session.inbox.enqueued","location":{…},"data":{"inboxID":"msg_<1>","sessionID":"ses_<1>","item":{"type":"user","payload":{"text":"Read hello.py, …","metadata":{"agent":"build","model":{…}}},"delivery":"steer"}}}
{"id":"evt_<5>","created":1796352794750,"type":"session.execution.started","data":{"sessionID":"ses_<1>"}}
{"id":"evt_<7>","created":1796352794776,"type":"session.inbox.delivered","location":{…},"data":{"sessionID":"ses_<1>","inboxID":"msg_<1>"}}
{"id":"evt_<8>","created":1796352796673,"type":"session.step.started","location":{…},"data":{"sessionID":"ses_<1>","agent":"build","model":{"id":"seaglass-alpha-free","providerID":"opencode","variant":"default"},"assistantMessageID":"msg_<2>","snapshot":"…","started":1796352794807}}
{"id":"evt_<9>","created":1796352796677,"type":"session.step.first-token","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>"}}
{"id":"evt_<10>","created":1796352796680,"type":"session.reasoning.started","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","ordinal":0}}
{"id":"evt_<11>","created":1796352796782,"type":"session.reasoning.delta","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","ordinal":0,"delta":"The user wants me to:\n1. Read hello.py …"}}
{"id":"evt_<13>","created":1796352797722,"type":"session.reasoning.ended","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","ordinal":0,"text":"<teks penuh>"}}
{"id":"evt_<12>","created":1796352797702,"type":"session.tool.input.started","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","id":"call_<1>","name":"read"}}
{"id":"evt_<14>","created":1796352797725,"type":"session.tool.input.ended","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","id":"call_<1>","text":"{\"path\": \"hello.py\"}"}}
{"id":"evt_<15>","created":1796352797727,"type":"session.tool.called","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","id":"call_<1>","input":{"path":"hello.py"},"executed":false}}
{"id":"evt_<16>","created":1796352797730,"type":"session.step.streamed","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>"}}
{"id":"evt_<17>","created":1796352797737,"type":"session.tool.success","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","id":"call_<1>","content":[{"type":"text","text":"Read file hello.py, lines 1-4\n…"}],"metadata":{"truncated":false},"executed":false}}
{"id":"evt_<18>","created":1796352797756,"type":"session.step.ended","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<2>","finish":"tool-calls","rawFinish":"tool_calls","tokens":{"input":14273,"output":12,"reasoning":68,"cache":{"read":14336,"write":0}},"cost":0,"snapshot":"…","files":[]}}
{"id":"evt_<19>","created":1796352797758,"type":"session.usage.updated","data":{"sessionID":"ses_<1>","cost":0,"tokens":{"input":14273,"output":12,"reasoning":68,"cache":{"read":14336,"write":0}}}}
{"id":"evt_<20>","created":1796352800252,"type":"permission.asked","location":{…},"data":{"id":"per_<1>","sessionID":"ses_<1>","action":"edit","resources":["notes.txt"],"save":["*"],"metadata":{"files":[{"file":"notes.txt","patch":"…","status":"added","additions":1,"deletions":0}]},"source":{"type":"tool","messageID":"msg_<3>","id":"call_<3>"}}}
{"id":"evt_<21>","created":1796352805177,"type":"session.renamed","location":{…},"data":{"sessionID":"ses_<1>","title":"greet() f-string in hello.py"}}
{"id":"evt_<22>","created":1796352826402,"type":"permission.replied","location":{…},"data":{"sessionID":"ses_<1>","requestID":"per_<1>","reply":"once"}}
{"id":"evt_<23>","created":1796352835251,"type":"session.text.started","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<4>","ordinal":0}}
{"id":"evt_<24>","created":1796352835355,"type":"session.text.delta","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<4>","ordinal":0,"delta":"Done. `hello.py` now returns"}}
{"id":"evt_<25>","created":1796352835446,"type":"session.text.ended","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<4>","ordinal":0,"text":"Done. `hello.py` now returns `f\"Hello, {name}\"`, and `notes.txt` contains `done`."}}
{"id":"evt_<26>","created":1796352835460,"type":"session.execution.succeeded","data":{"sessionID":"ses_<1>"}}
{"id":"evt_<27>","created":1796352882969,"type":"session.tool.failed","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<5>","id":"call_<3>","error":{"type":"aborted","message":"The user declined this tool call"},"executed":false}}
{"id":"evt_<28>","created":1796352882980,"type":"session.step.failed","location":{…},"data":{"sessionID":"ses_<1>","assistantMessageID":"msg_<5>","error":{"type":"aborted","message":"Step interrupted"},"rawFinish":"tool_calls","tokens":{…},"cost":0,"snapshot":"…","files":[]}}
{"id":"evt_<29>","created":1796352882982,"type":"session.execution.interrupted","data":{"sessionID":"ses_<1>","reason":"user"}}
{"id":"evt_<30>","created":1796352940575,"type":"session.revert.staged","location":{…},"data":{"sessionID":"ses_<1>","revert":{"messageID":"msg_<6>","snapshot":"…","files":[]}}}
{"id":"evt_<31>","created":1796352940577,"type":"session.revert.committed","data":{"sessionID":"ses_<1>","to":"msg_<6>"}}
```
Catatan: `session.tool.called` **tidak membawa `name`**; nama hanya ada di `session.tool.input.started`. `ordinal` mulai dari 0,
dihitung per jenis (teks/reasoning) per pesan asisten. `session.execution.failed` tidak terekam (lihat plan §4.3 untuk bentuknya:
`data.error.message`).

## 7. ID dan waktu

- `ses_…` (descending), `msg_…` (ascending): format `crates/opencode-kit/src/client/ids.rs`. `per_…`, `evt_…`, `call_…`:
  pakai format ascending yang sama dengan awalan masing-masing.
- `created`, `time.*`: milidetik epoch.
- `cursor` halaman: string opaque buatan jembatan (server memakai base64 JSON).

## 8. Devin (`devin acp`)

### 8.1 Handshake dan session

- `initialize` (≈2,1 s, menunggu koneksi MCP global milik pengguna):
  ```json
  {"protocolVersion":1,
   "agentCapabilities":{"loadSession":true,
     "promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},
     "mcpCapabilities":{"http":true,"sse":true},
     "sessionCapabilities":{"list":{},"delete":{},"additionalDirectories":{},"close":{}},
     "auth":{},"_meta":{"cognition.ai/…":true, …}},
   "authMethods":[{"id":"devin-browser","name":"Log in with browser","description":"Sign in via your browser"}],
   "agentInfo":{"name":"affogato","title":"Devin Agent","version":"3000.16.11"}}
  ```
- `session/new {cwd, mcpServers:[]}` (≈0,7 s) → `{sessionId:"<session-id>", modes:{currentModeId:"accept-edits", availableModes:[accept-edits, smart, ask, plan, bypass]}, configOptions:[mode, model (122 pilihan, default "swe-2-1-medium"), thought_level, …]}`.
  Segera diikuti `config_option_update`, `current_mode_update`, `session_info_update` (`_meta` saja), `available_commands_update` (84 perintah).
- `session/prompt` → `{stopReason:"end_turn", usage:{totalTokens, inputTokens, outputTokens, cachedReadTokens}, _meta:{"cognition.ai/userMessageId":"<uuid>"}}`.
- stderr: log tracing yang sangat ramai (puluhan baris per detik) → simpan hanya ekor 8 baris (plan §3).

### 8.2 Notifikasi yang diterima

| Update / method | Contoh (dipotong) | Perlakuan |
|---|---|---|
| `agent_thought_chunk` | `{"content":{"type":"text","text":"I need to perform file operations …"}}` — potongan besar, tanpa `messageId` | reasoning |
| `agent_message_chunk` | `{"content":{"type":"text","text":" rejected.txt` was rejected and"}}` | teks |
| `tool_call` / `tool_call_update` | bagian 8.3 | tool |
| `plan` | `{"entries":[{"content":"Run `touch rejected.txt`","priority":"medium","status":"in_progress"}, …]}` | `todowrite` |
| `usage_update` | `{"used":17711,"size":262144,"_meta":{"cognition.ai/inputTokens":17426,"cognition.ai/outputTokens":285}}` (sering dobel, satu dengan `_meta.subagent_context`) | konteks/token; **tanpa biaya** |
| `session_info_update` | `{"title":"Update hello.py, create notes.txt, and modify calc.py"}`; varian lain hanya `_meta` (`plugins_activated`, `daemon/sessionStatus`) | hanya bila ada `title` → `session.renamed` |
| `config_option_update`, `current_mode_update`, `available_commands_update` | — | simpan/abaikan; datang juga saat Idle |
| `_cognition.ai/output`, `_cognition.ai/mcp/serversChanged`, `_cognition.ai/thinking_complete`, `_cognition.ai/turn_stats`, `_cognition.ai/agent_stopped` | notifikasi (tanpa `id`) | abaikan |
| request agent→klien | hanya `session/request_permission` yang terlihat (`fs`/`terminal` diiklankan false) | lainnya → `-32601` |

### 8.3 Tool call

```json
{"sessionUpdate":"tool_call","toolCallId":"read:0#03584633…","title":"Read file","kind":"read",
 "locations":[{"path":"<proj>/hello.py"}],"rawInput":{"file_path":"<proj>/hello.py"},
 "_meta":{"cognition.ai/inferenceToolName":"read","cognition.ai/timestamp":"2026-12-04T03:00:36.890407+00:00"}}
{"sessionUpdate":"tool_call_update","toolCallId":"read:0#03584633…","status":"completed",
 "content":[{"type":"content","content":{"type":"text","text":"4 lines"}}]}

{"sessionUpdate":"tool_call","toolCallId":"edit:0#f1d45ba8…","title":"Edit file","kind":"edit",
 "content":[{"type":"diff","path":"<proj>/hello.py",
   "oldText":"def greet(name):\n    return \"Hello, \" + name\n\nprint(greet(\"world\"))\n",
   "newText":"def greet(name):\n    return f\"Hello, {name}\"\n\nprint(greet(\"world\"))\n",
   "_meta":{"cognition.ai/linesAdded":1,"cognition.ai/linesRemoved":1}}],
 "locations":[{"path":"<proj>/hello.py"}],
 "rawInput":{"file_path":"<proj>/hello.py","old_string":"    return \"Hello, \" + name","new_string":"    return f\"Hello, {name}\""},
 "_meta":{"cognition.ai/inferenceToolName":"edit"}}

{"sessionUpdate":"tool_call","toolCallId":"write:1#7be749ae…","title":"Wrote ./notes.txt","kind":"edit",
 "content":[{"type":"diff","path":"<proj>/notes.txt","newText":"done\n","_meta":{"cognition.ai/linesAdded":1,"cognition.ai/linesRemoved":0}}],
 "rawInput":{"file_path":"<proj>/notes.txt","content":"done\n"},"_meta":{"cognition.ai/inferenceToolName":"write"}}

{"sessionUpdate":"tool_call","toolCallId":"exec:0#2677c0fb…","title":"Ran touch","kind":"execute",
 "content":[{"type":"content","content":{"type":"resource","resource":{"mimeType":"text/x-shellscript","text":"touch spike-created.txt","uri":"tool://preview"}}}],
 "rawInput":{"command":"touch spike-created.txt"},"_meta":{"cognition.ai/commandNames":["touch"],"cognition.ai/inferenceToolName":"exec"}}
{"sessionUpdate":"tool_call_update","toolCallId":"exec:0#…","status":"in_progress","content":[{"type":"content","content":{"type":"text","text":"first-spike"}}],"_meta":{"cognition.ai/terminalPreview":true}}
{"sessionUpdate":"tool_call_update","toolCallId":"exec:0#…","status":"in_progress","_meta":{"terminal_exit":{"terminal_id":"…","exit_code":0,"signal":null}}}
{"sessionUpdate":"tool_call_update","toolCallId":"exec:0#…","status":"completed","content":[{"type":"content","content":{"type":"text","text":"Exited with code 0"}}]}
{"sessionUpdate":"tool_call_update","toolCallId":"exec:0#…","status":"failed","content":[{"type":"content","content":{"type":"text","text":"Tool execution was rejected: User rejected this tool call"}}],"_meta":{"cognition.ai/rejected":true}}
```
- `toolCallId` mengandung `:` dan `#`; format berubah-ubah (`call_<hex>#<hex>` juga terlihat). Jembatan memetakannya ke
  `call_…` buatan sendiri (peta per session) supaya aman di URL/JSON.
- Banyak `tool_call_update` `in_progress` berulang dengan isi parsial (preview terminal, `cognition.ai/cwd`); `completed`/`failed`
  sering **tanpa** `content` (isi terakhir ada di update sebelumnya) → simpan konten terakhir yang tidak kosong.
- Beberapa tool_call bisa terbuka paralel (2 read, lalu write + 2 edit sekaligus).

### 8.4 Izin

```json
{"jsonrpc":"2.0","id":"504147aa-…","method":"session/request_permission","params":{"sessionId":"<session-id>",
 "toolCall":{"toolCallId":"exec:0#2677c0fb…","_meta":{"cognition.ai/editableCommand":"touch spike-created.txt","cognition.ai/permissionRule":"Exec(touch)"}},
 "options":[{"optionId":"allow_once","name":"Allow","kind":"allow_once"},
   {"optionId":"allow_session","name":"Yes, allow `touch` commands (this session)","kind":"allow_always"},
   {"optionId":"allow_always","name":"Yes, always allow `touch` commands in `proj2`","kind":"allow_always"},
   {"optionId":"allow_always_global","name":"Yes, always allow `touch` commands in all projects","kind":"allow_always"},
   {"optionId":"switch_bypass","name":"Yes, switch to bypass mode","kind":"allow_always"},
   {"optionId":"reject_once","name":"Reject","kind":"reject_once"}]}}
```
- `id` request dari agent berupa **string UUID** → jembatan memakai `serde_json::Value` untuk id, bukan angka.
- Request datang tepat setelah `tool_call` yang bersangkutan (tool_call sudah tersimpan).
- `allow_once` → tool jalan; `reject_once` → `tool_call_update failed` + turn lanjut (K12).
- **Cancel saat izin tertunda:** setelah `session/cancel`, agent sendiri langsung mengirim `tool_call_update failed`
  ("Canceled due to user interrupt") dan respons prompt `stopReason:"cancelled"` (4 ms), **tanpa menunggu** jawaban izin.
  Jawaban `{"outcome":{"outcome":"cancelled"}}` yang dikirim belakangan tidak menimbulkan error.

### 8.5 Cancel

`session/cancel` (notifikasi) → respons `session/prompt` `{"stopReason":"cancelled","usage":{"totalTokens":0,…}}` dalam ±8 ms,
lalu `_cognition.ai/agent_stopped {cause:"cancelled"}`. Tidak ada `agent_message_chunk` setelahnya.

### 8.6 `session/list` dan `session/load`

- `session/list {cwd}` → `{"sessions":[{"sessionId":"<session-id>","cwd":"<proj>","title":"Create an empty held.txt file",
  "updatedAt":"2026-12-04T03:03:08+00:00","_meta":{"cognition.ai/createdAt":"2026-12-04T03:02:55.000Z","cognition.ai/hasUserMessages":true,
  "cognition.ai/isLocked":false,"cognition.ai/lockHolderPid":null, …}}]}`. Tanpa `cwd`: semua direktori, **50 per halaman**
  dengan `nextCursor`. `updatedAt` presisi detik. Tidak ada `sessionId` yang mengandung `/`.
- `session/load {sessionId, cwd, mcpServers:[]}`: **semua replay datang sebelum respons**; durasi 412–508 ms untuk 4 session uji
  kecil (9–25 update) di proses baru, didominasi startup. Session besar belum diukur (tidak memakai session nyata pengguna).
- Replay: `user_message_chunk` (dengan `_meta["cognition.ai/timestamp"]`, `clientMessageId`), `agent_thought_chunk`, `agent_message_chunk`,
  `tool_call`/`tool_call_update` (status akhir saja), `usage_update`, `config_option_update`, dst. **Hilang di replay:** isi diff
  (`newText:""`, tanpa `oldText`), `rawInput.old_string/new_string/content`; `plan` muncul sebagai tool_call `todo_write`.
  Stempel waktu asli tersedia di `_meta["cognition.ai/timestamp"]` → dipakai untuk `time.created` (fallback: sintetis monoton).

## 9. Pemetaan final ACP → OpenCode (menggantikan plan §4.3–§4.5 bila berbeda)

### 9.1 Prompt dan turn

| ACP / app | Jembatan |
|---|---|
| `POST …/prompt` saat Idle | simpan pesan user (id klien) → balas `{data: InboxItem}` → `session.inbox.enqueued` → `session.execution.started` → `session.inbox.delivered` → `session/prompt` → `session.step.started` (`assistantMessageID` baru) |
| update pertama dari agent | `session.step.first-token` (sekali per langkah) |
| `POST …/prompt` saat sibuk (`steer` atau `queue`) | simpan ke antrean, balas InboxItem, `session.inbox.enqueued`; setelah turn berjalan selesai (`end_turn`): `session.inbox.delivered` → `session/prompt` berikutnya dalam **eksekusi yang sama** (langkah baru, tanpa `execution.started` baru). ACP tidak punya steer di tengah turn → steer diperlakukan sebagai queue (R5) |
| `stopReason: end_turn` | tutup blok terbuka (`*.ended`) → `session.step.streamed` → `session.step.ended {finish:"stop", tokens, cost:0}` → `session.usage.updated` → bila antrean kosong: pesan `idle{outcome:"succeeded"}` di store + `session.execution.succeeded` |
| `stopReason: cancelled` | tool terbuka → `session.tool.failed {error:{type:"aborted",message:"Step interrupted"}}`; izin tertunda → jawab `cancelled` + `permission.replied`; `session.step.failed {error:{type:"aborted",message:"Step interrupted"}}` → `idle{outcome:"interrupted"}` + `session.execution.interrupted {reason:"user"}` |
| `refusal`, `max_tokens`, `max_turn_requests`, error JSON-RPC, agent mati | `session.step.failed {error:{type:"error",message}}` → `idle{outcome:"failed"}` + `session.execution.failed {error:{message}}` |
| token | `usage` dari respons `session/prompt` → `tokens:{input, output, reasoning:0, cache:{read:cachedReadTokens, write:0}}`; `usage_update.size` → `limit.context` model |

### 9.2 Blok streaming

`agent_thought_chunk` → reasoning, `agent_message_chunk` → teks. Blok baru bila jenis berganti atau setelah tool_call;
`ordinal` per jenis per pesan asisten mulai 0. Tulis store dulu, baru siarkan (plan §4.3).

### 9.3 Tool

Nama alat dipilih dari `_meta["cognition.ai/inferenceToolName"]`, fallback `kind`:

| Devin | Nama OpenCode | Input | Hasil |
|---|---|---|---|
| `read` / kind `read` | `read` | `{path: relatif ke cwd dari rawInput.file_path / locations[0]}` | `content` teks terakhir |
| `edit` / kind `edit` + `oldText` ada | `edit` | `{path, oldString: oldText penuh, newString: newText penuh}` bila keduanya ≤ 256 KB, selain itu potongan `rawInput.old_string`/`new_string` | **tanpa** `metadata.files` (app menghitung diff dari input, `files.rs:143-148`) |
| `write` / kind `edit` tanpa `oldText` | `write` | `{path, content: rawInput.content ?? newText}` | — |
| kind `edit` dengan >1 diff | beberapa part `edit` (satu per diff) | seperti baris `edit` | — |
| `exec` / kind `execute` | `shell` | `{command: rawInput.command, description: title}` | `content` = teks keluaran terakhir; `metadata:{status:"exited", exit: terminal_exit.exit_code}` (dibaca `crates/session-view/src/tools/mod.rs:191,281`) |
| `search`/`grep`, `fetch` | `grep` (`pattern`), `webfetch` (`url`) | dari `rawInput` | — |
| `todo_write` (replay) | `todowrite` | `{todos:[…]}` bila ada, else abaikan | — |
| lainnya (`delete`, `move`, `think`, `switch_mode`, `other`) | nilai `kind` | `rawInput` apa adanya | — |

Urutan event: `tool_call` → `session.tool.input.started {id, name}` → (saat jalan) `session.tool.called {id, input}` (input
dikirim **sekali**; `input.ended` tidak dikirim karena app tidak membacanya; `called` diulang hanya bila input tool yang sedang
jalan berubah) → `session.tool.progress` (hanya shell, keluaran) → `session.tool.success {content, metadata}` /
`session.tool.failed {error:{type: ditolak? "aborted" : "error", message}}`. `tool_call_update` untuk id yang tidak dikenal
diabaikan; part baru untuk tool yang sudah selesai ditulis langsung dengan status akhirnya; tool yang masih terbuka saat
`end_turn` ditutup Completed, saat Stop gagal `Step interrupted`.

Batas ukuran *(Fase 2.1)*: teks apa pun dalam satu part ≤ 256 KB (isi file `write`, teks penuh `edit`; lebih → potongan
`rawInput` bila muat, selain itu hanya `{path}`); input tool per pesan asisten ≤ 4 MiB (sesudahnya hanya `path`/`command`/
`url`/`pattern`, ≤ 1 KB); keluaran tool ≤ 256 KB; satu halaman pesan ≤ 16 MiB (minimal satu pesan), di bawah batas baca app
32 MiB (`crates/opencode-kit/src/client/http.rs:26`). Diff penuh dibuang dari memori setelah tool selesai.
Tidak ada generator unified diff di jembatan *(keputusan review)*.

### 9.4 Plan

`plan.entries[{content, status}]` → tool sintetis `todowrite` `input:{todos:[{content, status}]}`; `called` + `success` sekaligus,
satu tool baru tiap update `plan` (yang dibaca app hanya yang Completed, `features/timeline-extras/src/todos.rs:93-110`).

### 9.5 Izin

| Langkah | Jembatan |
|---|---|
| `session/request_permission` | ambil tool_call tersimpan → `permission.asked {id:"per_…", sessionID, action: nama tool (§9.3), resources: dari **semua** part (`command` / `url` / `pattern` / `path`, string kosong dibuang; fallback `_meta.editableCommand`), save: hanya bila pemilih "always" menemukan opsi → ["*"], source:{type:"tool", messageID, id: call_…}}`. Shell/file tanpa `message`/`metadata` seperti rekaman OpenCode (§4.4); aksi lain membawa `metadata.input` = `rawInput` (`crates/opencode-kit/src/model/pending.rs:89-94`). Datang saat turn sedang dibatalkan → langsung `cancelled` *(Fase 2.1)* |
| `POST …/reply {decision}` | `once` → opsi kind `allow_once`; `always` → **hanya** `optionId` dari allowlist berurutan `["allow_session", "allow_always"]` (tidak pernah `…global…`/`…bypass…`), tidak ada → seperti `once`; `reject` → opsi kind `reject_once`, fallback outcome `cancelled` (**tanpa** `reject_always`, R11). Balas 204, lalu `permission.replied {requestID, reply}`; izin yang sudah tidak menunggu → 404 *(Fase 2.1)* |
| Stop (cancel) | **saat itu juga**, per izin yang menunggu: tool-nya `session.tool.failed`, lalu `{"outcome":{"outcome":"cancelled"}}` ke agent + `permission.replied {reply:"reject"}`; urutan event `tool.failed → permission.replied → step.failed → execution.interrupted` *(Fase 2.1)* |
| turn berakhir dengan izin tertunda | sama (`cancelled` + `permission.replied`) |

### 9.6 Session dan ID

- **Store di disk (R3):** path dihitung di cabang `--acp-bridge` dari `apps/desktop/src/workspace/system/dirs.rs` `data()` +
  `acp-bridge/devin/` lalu dioper ke crate (crate tidak memanggil ke atas). Folder 0700, file 0600. JSONL per session +
  peta ID atomik (tmp + rename). Untuk session milik jembatan, store **menang** atas replay `session/load`.
- **ID (R1):** peta persisten `ses_… ↔ sessionId ACP`. Session baru dari app: `ses_` dari klien. Session dari `session/list`:
  `ses_` sintetis dengan format persis `crates/opencode-kit/src/client/ids.rs` (algoritma di-port ke `acp-bridge`,
  opencode-kit tidak diubah), **deterministik**: waktu dari `_meta.createdAt`, counter + sufiks dari hash `sessionId`.
- **Daftar (R8):** `session/list` **tanpa `cwd`**, ikuti `nextCursor` (50/halaman), hanya `hasUserMessages:true`, maks 500
  (`SESSION_INDEX_LIMIT`), digabung dengan session buatan jembatan; `updatedAt` ISO → ms. Session `isLocked` tampil tetapi
  prompt ditolak dengan error jelas; `session/close` saat keluar/hapus. Uji kunci di Fase 3.
- **Mesin load per session (B1):** `Unloaded → Loading → Active` (session buatan jembatan langsung `Active`).
  - `GET …/message` pada `Active` atau session yang ada di store: dari store (`[]` seketika untuk session baru).
  - `Unloaded` + tidak ada di store + **tanpa** header `X-OpenCode-Capabilities` (prefetch/hover) → **503**, tanpa efek samping
    (tidak memicu `session/load`). **Jangan pernah** `{data:[]}` untuk session yang belum dimuat.
  - Dengan header → mulai/ikut load, tahan balasan sampai load selesai, maks ±25 s, lalu 503. Load diserialkan (satu sekaligus).
  - `POST …/prompt` pada `Unloaded`: balas InboxItem segera → `session/load` (replay dibuang bila store ada) → `session/prompt`;
    load gagal → `session.step.failed` + `session.execution.failed`.
  - Replay hanya ke store (tidak disiarkan); `time.created` dari `_meta["cognition.ai/timestamp"]`, fallback sintetis monoton.
- **Proyek (B2):** `canonical = fs::canonicalize(dir)`; `project.id = hash(canonical)`; `projectID` session dihitung dari canonical.
  `/api/location?location[directory]=d` → `{directory: d persis seperti diminta, project:{id, directory: realpath, canonical: realpath}}`;
  tanpa query: direktori kerja jembatan. `/api/project`: satu entri per canonical unik dari peta, session list dan lokasi yang diminta.

## 10. Spike alias exe dan titik masuk

- **`resolve_program`** (`apps/desktop/src/plugin_host/services/process.rs:21-44`): hanya `"opencode"` yang di-resolve khusus
  (ke CLI sidecar); program lain dikembalikan apa adanya dengan `login_env()` sebagai env dasar, lalu dicari di `PATH`.
  Alias `"opencode-desktop"` → `std::env::current_exe()` cukup ditambah sebagai cabang kedua di fungsi ini (sebelum fallback),
  dengan `prefix_args: []` dan `base_env` dari `login_env()` (supaya `devin` di `PATH` login shell ditemukan oleh jembatan).
  `keepStdin` sudah ada di layanan proses (`crates/opencode-plugin-runtime/src/process/service.rs:154`, `process/mod.rs:307`).
- **`run_native`** (`apps/desktop/src/lib.rs:326-460`): mode CLI yang sudah ada (`askpass::run_if_asked` :353,
  `plugin_host::types::from_args` :363, `genui::skill::maybe_cli` :366) semuanya sebelum `storage::start()` (:375) dan
  single-instance (:381). Cabang `--acp-bridge` diletakkan **tepat setelah `askpass::run_if_asked()`** (sebelum `init_features`):
  sebelumnya hanya ada `commit_pages_on_demand`, `launch::trace::begin`, `telemetry::launched` (hanya menyimpan `Instant`) dan
  `attach_console` (Windows) — aman untuk proses jembatan. Exe tipis Windows ikut karena masuk lewat `run_native`.
- **Drive untuk verifikasi:** `OPENCODE_DRIVE=<nama> DRIVE_REGISTRY_DIR=<dir> RUNE_DIRS_ROOT=<dir> OPENCODE_SERVER_PASSWORD=<pw>
  opencode-desktop --server http://127.0.0.1:<port> --directory <proj>` dengan manifest
  `{"endpoints":{"ui":"ws://127.0.0.1:<port>"},"viewport":{"cols":1280,"rows":800},"display":{"scale":1,"theme":"dark"}}`;
  klien WebSocket tanpa header `Origin`, `simulation.handshake` lalu `ui.snapshot`/`ui.focus`/`ui.type`/`ui.enter`/`ui.captureImage`.
  Untuk server plugin (Fase 3) skenario yang sama dijalankan tanpa `--server`.

## 11. Keputusan review Fase 0 dan Fase 1

- **R1 — ID session:** semua session ACP memakai `ses_` sintetis (bagian 9.6), format persis `ids.rs`, deterministik.
- **R2 — Langkah:** satu pesan asisten per turn.
- **R3 — Store:** di disk, path dari `dirs::data()` + `acp-bridge/devin/` dioper dari app; 0700/0600; JSONL per session + peta
  ID atomik; store menang atas replay untuk session milik jembatan.
- **R4 — Rewind:** `revert/commit` menyembunyikan pesan dari store; riwayat Devin tidak ikut mundur (dikomentari di kode).
- **R5 — Steer:** = queue, dikirim setelah `end_turn`.
- **R6 — Mode Devin:** `accept-edits` dibiarkan.
- **R7 — Stub 404 vs kosong:** diukur di Fase 1: `client-mcp` dicoba ulang sekali per ±60 s terhadap 404 (server asli:
  WebSocket yang tersambung ulang tiap ±12 s); `rpc/experimental.browser/attach` 404 dijawab dalam <1 ms dan prompt menyusul
  tepat setelah balasan `POST /api/session` (jeda create→prompt ±1,1 s seluruhnya dari `session/new`). **Keputusan: 404 tetap**
  untuk `client-mcp`, `experimental/flag`, `rpc/experimental.browser/*`.
- **R8 — Daftar session:** `session/list` tanpa `cwd`, hanya `hasUserMessages:true`, maks 500; `isLocked` tampil, prompt ditolak
  dengan error jelas; `session/close` saat keluar/hapus; kunci diuji di Fase 3.
- **R9 — Hapus session (Fase 3):** `DELETE /api/session/:id` menghapus juga di agent (`session/delete`, Devin mengiklankan
  `sessionCapabilities.delete`). App sudah mengonfirmasi dan memberi Undo 8 s sebelum mengirim DELETE
  (`features/session-menu/src/delete.rs:1-10`), jadi DELETE yang sampai adalah keputusan akhir. Pengaman: session `isLocked` → 409
  tanpa hapus; session yang berjalan/dimuat → cancel, `session/close`, lalu `session/delete`; gagal atau tidak didukung → 5xx
  (app mengembalikan session dengan toast gagal), tanpa jatuh diam-diam ke "lupakan"; tombstone di peta tetap dipakai.
  Sampai Fase 3, perilaku Fase 1 (lupakan + `session/close`) berlaku. Syarat dari review: spike dulu nama dan semantik
  `session/delete` Devin; rantai cancel → close → delete selesai < 15 s dan idempoten; `isLocked` dibaca ulang tepat sebelum
  hapus (flag daftar bisa basi 30 s); putuskan nasib tombstone Fase 1 yang session-nya masih hidup di Devin; ingat daftar
  (R8) memuat semua session CLI Devin pengguna, jadi ini menghapus riwayat di luar app. Menghapus session yang turn-nya
  masih hidup harus lebih dulu membatalkan turn (`session/cancel`) dan menjawab setiap izin yang menunggu dengan `cancelled`
  (+ `permission.replied`), baru `session/close` dan `session/delete` *(review Fase 2)*.
- **R10 — Clippy:** error `scripts/clippy.sh` lama di crate lain (408 di Fase 1, mis. `browser-pane`, `browser-policy`,
  `surfaces/browser`) ditangani di luar branch ini. Patokan per fase: `cargo clippy -p acp-bridge --all-targets -- -D warnings`
  bersih; nol error clippy di file `apps/desktop` yang disentuh (grep path di keluaran `clippy.sh`); jumlah error `clippy.sh`
  tidak naik dari baseline 408 (dicatat di `docs/acp-progress.md` tiap fase). Gerbang sebenarnya: **nol diagnostik di path
  yang disentuh** (hitungan total hanya pengaman lemah). `rust-toolchain.toml` mem-pin 1.99.1, jadi `dev` upstream dicek dengan
  toolchain yang sama **sebelum PR** (AGENTS.md menuntut nol), bukan ditunda tanpa batas.
- **R11 — Izin sebelum Fase 2:** `session/request_permission` dijawab `reject_once` otomatis, lalu `cancelled` (**tanpa**
  `reject_always`: itu menyimpan aturan tolak permanen yang tidak pernah diputuskan pengguna), sebagai batasan sementara
  yang fail-closed; digantikan dock izin Fase 2. Bukan jaminan keamanan: edit/tulis file dan perintah "aman" tetap jalan
  tanpa izin (K11/R6); jangan sampai ke pengguna sebelum Fase 2.

- **R9 diimplementasikan (Fase 3):** spike Devin `session/delete` (cepat, idempoten, `-32016` saat load sesudahnya);
  detail perilaku di `docs/acp-progress.md` Fase 3 dan `crates/acp-bridge/src/admin.rs`.
- **Fase 3 — endpoint jembatan sendiri (bukan API OpenCode):** `GET /acp/status` →
  `{state: starting|ready|auth|authenticating|failed, message, signIn}`; `POST /acp/authenticate` → 204 / 409 / 504.
  `GET /api/fs/list` diimplementasikan (path absolut, `~` diekspansi). Jembatan keluar saat stdin-nya tertutup.

## 12. Catatan tambahan dari review

- `--dirs-root=` hanya dihormati build debug (`apps/desktop/src/lib.rs:343-349`); untuk verifikasi pakai env `RUNE_DIRS_ROOT`.
- Pesan `idle` masuk ke transkrip **hanya lewat halaman pesan**: `apply_idle` membaca `eventID`
  (`crates/opencode-kit/src/model/notice.rs:287`), sedangkan event `session.execution.*` diberi `executionEventID`
  (`crates/opencode-kit/src/client/sse.rs:106-107`), jadi tidak ada notice idle dari stream. Jembatan tetap memakai sufiks
  yang sama untuk id pesan `idle` dan id event penutup eksekusi; tidak merugikan. *(dikoreksi review Fase 1)*
- **Fase 2 (catat saja):** Stop + antrean — setelah cancel, steer yang menunggu dikirim sebagai eksekusi baru, queue tetap di
  inbox; cancel di tengah eksekusi panjang belum diuji.

## 13. § omp — agent ACP kedua (omp 19.0.1, 4 Des 2026)

Sumber: rekaman JSON-RPC stdio langsung ke `omp acp` (skrip Bun, klien tanpa `fs`/`terminal`), proyek uji git di folder
scratch, kredensial omp pengguna, `--max-cost 2`. Skenario: initialize → `session/new` → baca + edit + tulis (izin Allow
once) → pindah + hapus file (izin Reject) → shell (Always allow) → shell exit 3 → teks panjang + `session/cancel` → shell
dengan izin terbuka + `session/cancel` → `session/list` (dengan/tanpa `cwd`) → `session/close` → proses baru: `session/load`
→ tanpa kredensial (`PI_CODING_AGENT_DIR` kosong). Contoh di bawah disamarkan (`<proj>`, `<uuid7>`). Session uji dihapus
dari penyimpanan omp sesudahnya.

**Isolasi:** `--session-dir <dir>` memindahkan penyimpanan session baru, tetapi `session/list` dan `session/load` tetap
membaca penyimpanan biasa (`~/.omp/agent/sessions/<cwd>`): session di `--session-dir` tidak terdaftar dan `session/load`
menjawab `-32603 … ACP session not found`. `session/list` tanpa `cwd` memuat **seluruh** riwayat omp pengguna (semua proyek).

| # | omp | Devin (pembanding) | Jembatan |
|---|---|---|---|
| O1 | `initialize`: `agentInfo {name, title:"omp"}`; `authMethods` hanya `{id:"agent"}` (tanpa `type`); `sessionCapabilities {list, fork, resume, close}`, **tanpa `delete`**; `loadSession`; `promptCapabilities {image, embeddedContext}`; `_meta.steering.supported` | `devin-browser`, `delete` ada | `Caps::of` memilih `agent`; delete → 501 (D2); `--title omp` dari plugin |
| O2 | Tanpa kredensial: `session/new` **berhasil** (katalog berisi 1 model lokal), prompt → `-32603 "Internal error"` dengan `data.details` "No model selected. Use /login, set an API key environment variable, …"; `authenticate {methodId:"agent"}` → `{}` tanpa efek | `-32000` (`auth_required`) | Error RPC memakai `data.details` (`rpc.rs`); omp tidak pernah masuk `auth`; pesan omp tampil sebagai kegagalan turn |
| O3 | `session/new` → `configOptions`: `mode` (`default`, `plan`), `model` (`<provider>/<model>`, mis. `anthropic/claude-opus-5-5`, 30 pilihan), `thinking` kategori `thought_level` (`off`, `auto`, …); juga `modes`. Tanpa `speed`, tanpa `_meta` per model | kategori sama + `speed` | Katalog Fase 4 berlaku apa adanya; app membagi id di `/` pertama (`omp/anthropic/…`) |
| O4 | **Izin datang sebelum `tool_call`**; `params.toolCall` membawa `title`, `kind` (shell: `execute`; pindah/hapus di dalam edit: **tanpa** `kind`), `rawInput`, `locations`, `content`. Opsi: `allow_once`, `allow_always`, `reject_once`, `reject_always` (nama dan `kind` sama). "Always" berlaku untuk thread itu | izin setelah `tool_call`, hanya id (K10) | Call dibuat dari request bila belum dikenal (`permission.rs`); tanpa `kind` + ada `locations` → `edit`; `allow_always` sudah di `ALWAYS` |
| O5 | `tool_call` membawa `name` (`read`, `edit`, `write`, `bash`); `read {path}`; `write {path, content}` kind `edit`; `bash {command}` kind `execute` | `_meta["cognition.ai/inferenceToolName"]` | `name` → nama tool (`tools.rs`) |
| O6 | Edit: `rawInput {input:"[file#hash]\nPUT 1.=1:\n+…"}` (skrip edit omp, tanpa path), `tool_call` tanpa `locations`; diff utuh (`content[type=diff] {path, oldText, newText}`) hanya di update `completed`. Pindah: `MV <tujuan>` di skrip yang sama | snippet `old_string`/`new_string` | Diff utuh → `edit {path, oldString, newString}` saat selesai; sebelum itu `edit {path:""}` |
| O7 | Shell: output di `content` (`"$ cmd"`, output, output tanpa newline) dan `rawOutput.content`; kode keluar `rawOutput.details.exitCode`; exit ≠ 0 → `status:"failed"`. `rawOutput.details.trace` besar (tidak dibaca) | `_meta.terminal_exit` | `exitCode` → `Exited`; `failed` dengan kode → selesai dengan `exit` (seperti bash OpenCode) |
| O8 | Ditolak: `failed`, teks "Tool call rejected by user (edit)"; izin dibatalkan: `failed`, "Permission request cancelled". Tanpa penanda `_meta` | `cognition.ai/rejected` | Penolakan diturunkan dari jawaban dock (`AskState::Replied { decision }`) |
| O9 | `session/cancel`: prompt dijawab `stopReason:"cancelled"` dalam ±10 ms, juga saat izin terbuka (izin dijawab `cancelled` sesudahnya tidak masalah) | sama | Tidak berubah |
| O10 | `usage_update {size: 1000000, used, cost: {amount (kumulatif USD), currency}}`; `session_info_update` hanya `updatedAt` (judul tidak dikirim di uji ini); `available_commands_update` (129 perintah) | tanpa biaya, `size` 262144 | Biaya dan `size` belum dipakai (`cost: 0`, `CONTEXT`); diabaikan diam-diam |
| O11 | `session/list` entri `{sessionId (UUIDv7), cwd, title?, updatedAt, _meta {messageCount, size}}`; tanpa `nextCursor` di uji (15 entri); `cwd` memfilter | `cognition.ai/createdAt`, `hasUserMessages`, `isLocked` | `created` dari UUIDv7 (`ids::uuid7_ms`) agar id `ses_` stabil; tidak ada `isLocked` |
| O12 | Replay `session/load`: `user_message_chunk` dan `agent_message_chunk` dengan `messageId` (tanpa waktu, tanpa `clientMessageId`), `tool_call` + `tool_call_update` akhir; **tanpa reasoning**; jawaban `session/load` membawa `configOptions` | `cognition.ai/timestamp`, `clientMessageId` | Batas pesan user dari `messageId`; waktu dihitung dari pembuatan session (`Replay::since`) |
| O13 | Probe katalog tidak bisa dihapus | `session/delete` | Probe ditutup (`session/close`) dan dicatat di `Bridge::probes` (bukan tombstone, yang dibuang setelah daftar lengkap) |

**Batasan omp di app:** tanpa MCP (omp di ACP hanya memakai MCP dari klien; jembatan mengirim `[]`); sign-in hanya di terminal
omp (`/login`); session tidak bisa dihapus (501); tidak ada penanda session terbuka di TUI omp; mode `always-ask` omp butuh form
persetujuan omp yang tidak dimiliki jembatan.

## 14. § Pi — agent ACP ketiga lewat `pi-acp` (pi-acp 0.0.35, pi 1.8.0, 4 Des 2026)

Sumber: rekaman JSON-RPC stdio ke `pi-acp` 0.0.35 (dipasang di prefix scratch, bukan global), `HOME` scratch berisi symlink
`auth.json` pengguna dan salinan `settings.json`/`models-store.json` (session uji dan `~/.pi/pi-acp/session-map.json` pengguna
tidak tersentuh: jumlah file dan checksum sama sebelum/sesudah), model `anthropic/claude-haiku-4-5`, thinking `off`; dan kode
sumber pi-acp (gitHead `41fb17a`, review Mythos). Contoh disamarkan.

pi tidak punya ACP sendiri: `pi-acp` (Node, `engines` ≥ 20, README: Node 22+, pi ≥ 0.81) menjalankan `pi --mode rpc` per
session. Rantai proses: jembatan → node `pi-acp` → `pi`.

| # | pi-acp | Devin/omp (pembanding) | Jembatan |
|---|---|---|---|
| P1 | `agentInfo {name:"pi-acp", title:"pi ACP adapter"}` | nama = perintah | `--name pi --title Pi` dari plugin (`name` juga id provider/agent di API dan folder data) |
| P2 | `authMethods` hanya `{id:"pi_terminal_login", type:"terminal"}`. Tanpa kredensial `session/new` → `-32000` "Authentication required: Configure an API key or log in with an OAuth provider." (pi-acp juga memakai `-32000` untuk teks "permission denied"/"403"/"forbidden") | `-32000` + `authenticate` | Agent tanpa metode sign-in yang bisa dijalankan jembatan **tidak** masuk `AuthRequired` (D6); permintaan gagal dengan pesan agent + "(sign in to Pi in a terminal, then try again)" (`admin.rs` `auth_needed`, `agent_error`) |
| P3 | `sessionCapabilities {list, delete}`, `loadSession`; tanpa `close`, `fork`, `resume`. `session/close` → `-32601` | ada `close` | Jawaban apa pun diterima; tidak diubah |
| P4 | `session/delete` → `{}`; file session pi dihapus; hilang dari `session/list` | Devin sama | R9 berlaku |
| P5 | Izin hanya dari ekstensi pi (`confirm` → opsi ya/tidak, `select` → semua opsi `kind: allow_once`, call `pi-ui-<id>` kind `other`); tool bawaan pi tidak meminta izin | izin per tool | Tidak ada dock untuk tool bawaan (batasan); request tanpa opsi menolak (`select`) dibatalkan (D8) |
| P6 | `configOptions`: `model` (16, `anthropic/…`), `thought_level` (`off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` menurut model); **tanpa** kategori `mode`. Field lama `modes` berisi tingkat thinking; `current_mode_update` (tingkat thinking) dikirim setelah tiap `set_config_option` | `mode` ada | Agent cadangan (`pi`) di `/api/agent` bila katalog tanpa mode; `current_mode_update` diabaikan bila katalog tanpa mode (`config.rs` `follows_modes`) |
| P7 | `tool_call` tanpa `name`; `title` = nama tool (`read`, `edit`, `write`) atau, untuk bash, **perintahnya**; bash tanpa `rawInput`, `content: [{type:"terminal"}]`, output bertahap di `_meta.terminal_output.data`, `_meta.terminal_exit.exit_code` = **1** untuk kode keluar apa pun ≠ 0 (kode asli hanya di teks "Command exited with code 3"), `status:"failed"`. Edit: `rawInput {path, edits:[{oldText,newText}]}`, diff utuh (`content[type=diff]`, path relatif) saat selesai; write: diff dengan `oldText: null` | `rawInput.command`, output di `content` | Perintah dari `title` bila `rawInput` kosong; output dikumpulkan dari `terminal_output.data`; snippet dari `edits` tunggal (`tools.rs`) |
| P8 | Replay `session/load`: `user_message_chunk`/`agent_message_chunk` tanpa `messageId` dan tanpa waktu; `tool_call` dengan `rawInput: null`, bash ber-`title` `"bash"` (perintah hilang), edit tanpa path (hanya teks `-1 …/+1 …`); `configOptions` di jawaban `session/load` | Devin bertanda waktu, omp `messageId` | Waktu dari UUIDv7 (§13); baris tool replay miskin (batasan) |
| P9 | Startup info: jawaban `session/new` membawa `_meta.piAcp.startupInfo` (mis. "pi v1.8.0\n---\n"), lalu teks yang **sama persis** dikirim sebagai `agent_message_chunk` tanpa `_meta` sesaat sesudahnya | — | Disaring: chunk pertama yang sama persis dengan teks itu dibuang (`Bridge::preludes`, `stream.rs`) |
| P10 | Error turn → `stopReason:"end_turn"`; teks adapter ("Retrying…", "Queued message…") sebagai teks asisten | error RPC | Tidak bisa dibedakan (batasan) |
| P11 | **Satu pi hidup per koneksi**: `session/new`/`session/load` menghentikan pi session lain. Diuji: turn A (`sleep 12`) → `session/new` B → prompt A **tidak pernah dijawab** (timeout 40 s); `session/cancel` ke A tidak berefek | banyak session | `--one-session` (D5, `single.rs`): sebelum `new`/`load`, turn lain dibatalkan dan berakhir gagal "Pi runs one session at a time: opening another session stopped this one", antreannya menunggu pengguna; prompt berikutnya ke session itu dihidupkan lagi oleh pi-acp (`restoreSession`: `session/prompt`, `set_config_option` tanpa `closeAllExcept`); pembukaan (daftar pertama, probe, create, load) satu per satu |
| P12 | `session/list` → `{sessionId (UUIDv7), cwd, title (prompt pertama, dipotong), updatedAt}`, `nextCursor` (offset, halaman 50); tanpa `cwd` = cwd session terakhir yang dibuka (semua bila belum ada) | semua | Baca pertama tanpa `cwd`; penyegaran per folder session yang dikenal; tombstone hanya dibuang setelah baca pertama (D7, `list.rs`) |
| P13 | `session_info_update` membawa `title` (prompt pertama) dan `_meta.piAcp {queueDepth, running}`; `usage_update {used, size}` tanpa biaya | | Judul dipakai; `_meta` diabaikan |
| P14 | pi-acp ada, `pi` tidak di PATH → `session/new` `-32603` "Could not start pi: executable not found (command: pi). … Install it via `npm install -g @earendil-works/pi-coding-agent` …" | | Pesan diteruskan apa adanya |
| P15 | Latensi: `initialize` ±0,3 s; `session/new` 0,7–0,9 s (`pi --version` ×2 + `npm view`); `session/load` 0,15 s | | Jauh di bawah 12 s / 25 s |

**Batasan Pi di app:** tidak ada dock izin untuk tool bawaan pi; satu session aktif sekaligus (membuka/membuat session Pi lain
menghentikan turn yang berjalan); tanpa MCP; login hanya di terminal (`pi`, lalu login provider); kode keluar perintah selalu 1
bila gagal; error pi tampil sebagai balasan biasa; replay tanpa perintah/path; prompt berawalan `/` dicegat pi-acp (slash command
pi); Windows tidak didukung (`pi-acp.cmd`).

## 15. Terminal session (Fase 5)

Tab Terminal di session jembatan. Bentuk kawat diambil dari klien app karena sumber server resmi tidak ada di mesin ini: `crates/opencode-kit/src/persistent_pty.rs` (HTTP), `crates/terminal/src/persistent_pty.rs` dan `connection.rs` (WebSocket). Implementasinya ada di `crates/acp-bridge/src/term.rs` dan `term_ws.rs`.

- **Kapabilitas:** `/api/info` → `capabilities: {"persistentPty": true}`. App tidak membaca kapabilitas ini (tab Terminal muncul untuk setiap server live), tapi nilainya disamakan dengan server resmi. Ini menggantikan catatan §2 "`capabilities: {}`".
- **Endpoint** (semua dengan Basic auth, kecuali socket):

| Rute | Jawaban |
|---|---|
| `GET /api/experimental/session/:sid/terminal` | `{data:[Info]}` |
| `POST /api/experimental/session/:sid/terminal` `{title, cwd?, command?, args, env, size?}` | `{data:Info}`. Tanpa `command`: shell pertama dari `GET /api/config/shell` (Windows: pwsh, powershell, Git Bash, cmd; selain itu `$SHELL -l`). Ada `TERM=xterm-256color` dan `COLORTERM=truecolor`; rahasia jembatan dihapus dari env. Maksimal 32 terminal dan 48 socket. |
| `PUT /api/experimental/persistent-pty/:id` `{title: str\|null}` | `{data:Info}`. `null` mengembalikan judul awal. Event socket `title_changed`. |
| `DELETE /api/experimental/persistent-pty/:id` | 204. Shell dimatikan, socket ditutup 4404. |
| `GET …/:id/snapshot` | `{data:{info, checkpoint}}`. `checkpoint` berisi `""` selama `head == 0`. |
| `POST …/:id/connect-token` | `{data:{ticket}}`: 128 bit, sekali pakai, berlaku 60 detik, terikat ke satu terminal. |
| `GET …/:id/connect?ticket&cursor&attachment_id&role=observer\|takeover=true&input_protocol=1` (upgrade) | Socket. Tanpa `Authorization`, karena tiket adalah satu-satunya kredensial. Tiket salah atau terpakai → 401 sebelum upgrade. |

- **Info:** `{id:"pty_…", sessionID, title, userTitle, cwd, status:"running"|"exited", exitCode, size:{cols,rows}, output:{head,tail}, command}`.
- **Output:** model pull. Tiap socket mengirim dari posisinya sendiri saat di-poke, sehingga klien lambat hanya menahan dirinya sendiri. Socket yang tertinggal dari `head` mendapat reset `resized` dengan checkpoint. Output disimpan mentah hingga 4 MB. `head` adalah jumlah byte yang sudah dibuang, `tail = head + panjang`. Tanpa emulator VT, replay berasal dari byte mentah. Setelah ada byte yang dibuang, `checkpoint` berisi sisa output yang dipotong di batas baris.
- **Socket keluar:**
  - urutannya `attached {role, inputProtocol:1, info}`, lalu replay biner dari `cursor`, lalu `replay_complete`, lalu output live;
  - pesan kendali: `resized {cols, rows, checkpoint}` (≤ 256 KB terakhir, karena klien mereset layar), `controller_changed {attachmentID|null}`, `title_changed`, dan `exited {exitCode}` yang diikuti close 1000;
  - terminal yang tidak ada atau sudah keluar ditutup 4404 sebelum `attached`.
- **Socket masuk:** frame biner `flag u8 | cols u16be | rows u16be | input`. Aturannya:
  - frame ukuran saja (`flag 0`) mengambil alih kendali;
  - input dari selain pengendali dibuang, dan observer tidak pernah mengendalikan;
  - ukuran baru dari pengendali → PTY di-resize, lalu `resized` disiarkan.
- **Pengendali:** `takeover=true`, atau attachment pertama, menjadi pengendali. Saat pengendali lepas, `controller_changed null` dikirim.
- **Kueri terminal:** dijawab jembatan (`term::answers`): DA1, DSR 5n, dan CPR di Windows (ConPTY). Klien membuang jawaban emulatornya sendiri.
- **Umur terminal:** shell yang keluar langsung hilang dari daftar, dan token atau snapshot berikutnya mendapat 404, karena app menutup tab tanpa DELETE. Shell hidup bersama jembatan. Session dihapus → terminalnya diakhiri. Jembatan keluar → semua shell diakhiri. Terminal tidak bertahan setelah app di-restart, berbeda dengan server resmi yang hidup terpisah.
- **Event SSE** `persistent-pty.*` tidak dikirim: app sudah menambah tab dari jawaban POST (`features/terminal-surface/src/calls.rs:255-272`).
- **Crate:** `portable-pty 0.9` (PTY Unix dan ConPTY Windows, dengan `unsafe` di dalam crate itu, sehingga jembatan tetap `forbid(unsafe_code)`) dan `tungstenite 0.28` (handshake ditulis sendiri lewat `derive_accept_key`).


## 16. Delegasi lewat MCP (Fase 0 dan 1, 5 Des 2026, branch `feat/acp-delegate`)

Rencana: `docs/acp-delegate-plan.md` (rev 3). Bagian ini mencatat jawaban spike Fase 0 dan kontrak yang dipasang di Fase 1. Semua uji memakai app Drive terisolasi (`RUNE_DIRS_ROOT`), proyek git kecil di scratch, dan model default Devin.

### 16.1 Jawaban Fase 0

**(a) Orchestrator dan batas waktu tool (pertanyaan 1).** Stub MCP stdio yang tidur N detik, dipasang lewat konfigurasi sementara saja (`OPENCODE_CONFIG=<tmp>`, `claude -p --mcp-config <tmp> --strict-mcp-config`; konfigurasi asli pengguna tidak disentuh):

| Jalur | 70 detik | 330 detik | Catatan |
|---|---|---|---|
| Claude Code 2.1.336 (`claude -p`, `--mcp-config`) | selesai, hasil diterima | selesai (5 m 35 s) | mengirim `_meta.progressToken` dan `claudecode/toolUseId` |
| OpenCode 2.3.2, agent biasa (`opencode/big-pickle`), MCP dari `opencode.json` | selesai | selesai | tool muncul sebagai `tools.<server>.<tool>` lewat Code Mode; mengirim `progressToken` dan `ai.opencode/sessionID` |
| OpenCode 2.3.2, **Claude Agent** (`claude-agent/haiku`), MCP dari `opencode.json` | selesai | selesai | sama |
| OpenCode 2.3.2, Claude Agent, MCP **hanya** di `.mcp.json` proyek (format Claude Code) | — | — | **tidak dipakai**: model menjawab "tidak ada tool", stub tidak pernah dijalankan |

- **Jawaban 1:** Claude Agent di OpenCode memakai MCP dari `opencode.json`, bukan dari `.mcp.json` proyek milik Claude Code. Maka pendaftaran untuk jalur ini lewat `opencode.json` (Fase 3, dengan izin pengguna).
- **Batas waktu:** tidak ada batas yang ketemu sampai 330 detik di ketiga jalur. Bawaan 50 detik per panggilan tetap konservatif; `ACP_MCP_WAIT_SECONDS` bisa dinaikkan. Di atas 330 detik tidak diukur.
- **Tidak diuji:** jalur "agent OpenCode biasa dengan provider Anthropic" (mesin ini tidak punya kredensial provider `anthropic`; `opencode/big-pickle` mewakili agent OpenCode biasa) dan `~/.claude.json` tingkat user untuk Claude Agent (butuh menyentuh konfigurasi asli).

**(b) Mode hanya-baca (pertanyaan 2).** Tugas: tulis `ro-write.txt` dan jalankan `touch ro-shell.txt`; lalu diulang dengan perintah "wajib mencoba kedua panggilan tool". Hasil dari lewat `delegate` ke tiap agent:

| Agent / mode | Tulis berkas | Shell | Kesimpulan |
|---|---|---|---|
| Devin `plan` | tidak dicoba: agent menjawab "diblokir mode Plan"; tidak ada panggilan tool sama sekali, juga saat dipaksa | idem | berkas tidak pernah dibuat (2 uji). **Tidak terbukti ditegakkan harness**: agent sendiri bilang uji ini "tidak menentukan apakah harness akan menolak". Anjuran. |
| Devin `ask` | idem ("Ask mode tidak mengizinkan menulis berkas") | idem | sama: anjuran |
| omp `plan` | **ditegakkan harness**: tool `write` gagal dengan "Plan mode: the working tree is read-only. Write your plan to a local://<slug>-plan.md file instead." | **tidak diblokir**: `touch` menjadi permintaan izin (`needs_permission`); kalau pengguna menyetujui, berjalan | tidak hanya-baca selama izin shell bisa disetujui |
| omp `default` (kontrol) | berkas dibuat tanpa bertanya | minta izin | — |
| Devin `accept edits` (kontrol) | membuat berkas lewat **shell**, bukan tool edit | minta izin | tiap task yang menulis berkas lewat shell berhenti di `needs_permission` sampai pengguna menyetujui |

- **Jawaban 2:** belum ada mode yang terbukti hanya-baca di harness. Devin: perilaku (agent menolak mencoba), bukan penolakan terukur; omp `plan`: blokir tulis, tapi shell hanya diminta izin. Maka rencana Fase 2 tetap: reviewer di worktree sekali pakai dan `reviewer_modified`.
- Catatan: satu delegasi Devin (`accept edits`, tulis `hello.txt`) berakhir `failed` dengan "The model ended its turn without a response" setelah izin shell disetujui, padahal berkasnya terbentuk (`changed_files` benar). Tugas yang sama dengan `bypass permissions` selesai `idle` dengan jawaban. Ini perilaku agent atau modelnya, bukan jembatan; `error` di Status meneruskan kalimat agent apa adanya.

**(c) Session di folder yang belum dibuka di server itu (pertanyaan 3).** Delegasi ke folder yang bukan proyek di app (`proj3`): session tampil di **daftar session Devin di Home** (kelompok "Today", dengan nama folder dan titik biru belum dibaca), judulnya ber-`⇢` dan bisa dibuka dari sana (dock izin, riwayat). Folder itu **tidak** menjadi baris proyek di sidebar app (sidebar hanya memuat proyek yang ditambahkan di app; di Drive, baris proyek di bawah server Devin tidak bisa dikembangkan untuk dicek). Pelaporan worktree sebagai sandbox (Fase 2) tetap perlu uji terpisah.

**(d) Umur proses `--acp-mcp` di Windows terhadap update app (M9).** **Hanya alasan, tidak ada mesin Windows.** Proses ini dijalankan orchestrator (bukan plugin), jadi app tidak bisa mematikannya seperti jembatan. Di Windows exe yang berjalan terbuka tanpa `FILE_SHARE_DELETE`, sehingga folder instalasi yang di-rename oleh updater (`launch::leave_install_folder`) dan penimpaan exe bisa gagal selama proses itu hidup. Proses ini sudah melewati `compat_layer::shed` dan `leave_install_folder` (cabang flag ada di `run_native` sesudahnya), jadi cwd-nya bukan folder instalasi. Pilihan untuk Fase 3, belum dipasang: (1) mendaftarkan MCP lewat salinan exe di folder data yang tidak ditimpa update, (2) MCP keluar sendiri bila versi jembatan (`bridge_version`) berubah dari yang dilihatnya, sehingga orchestrator menyalakannya ulang, (3) updater menunggu atau memberi tahu soal proses `--acp-mcp`. macOS tidak punya masalah ini: bundle `.app` boleh diganti saat prosesnya berjalan.

### 16.2 Token delegasi dan lingkupnya

- Jembatan membuat token kedua (128 bit acak, hex) saat mulai. `Guard` menerima Basic `opencode:<password>` (lingkup **penuh**) atau `opencode:<token>` (lingkup **delegasi**); keduanya dibandingkan waktu-konstan; token kosong tidak pernah cocok. Pengecekan lingkup ada di `serve_connection` **sebelum** rute berkas dan terminal (`crates/acp-bridge/src/http.rs`, `endpoint.rs`). Di luar lingkup: **403** `{_tag:"Forbidden"}`; kredensial salah atau kosong: 401.
- **Lingkup delegasi (rev review H2)**, GET kecuali dinyatakan lain: `api/info`, `api/agent`, `api/model`, `acp/status`, `api/session/active` (hanya id), `api/event` (dipangkas, lihat di bawah), `acp/delegate` (daftar delegasi) dan, **hanya untuk session yang sudah di-`mark`**, `api/session/:id`, `…/message`, `…/permission` (hanya baca), `…/inbox`, `…/diff`, `acp/delegate/:sid`; POST: `api/session` (buat), `…/prompt`, `…/interrupt`, `…/model`, `…/agent` (keempatnya hanya untuk session yang sudah di-`mark`), `acp/delegate/mark`. **Dicabut dari rencana awal:** `api/vcs/*` (menerima folder apa pun dan menjalankan git dengan konfigurasi repo itu), daftar `api/session`, dan `…/message/:mid`. Git dijalankan `acp-mcp` di prosesnya sendiri.
- **Terukur** (jembatan mandiri dengan password diketahui, Devin asli): dengan token, GET/POST pada session milik pengguna (tanpa `mark`) semuanya 403; `vcs/status`, `vcs/diff`, `vcs`, daftar session, `message/:mid`, `api/project`, `fs/*`, terminal, balasan izin, `DELETE`, `PATCH` semuanya 403; kredensial salah atau kosong 401.
- `capabilities` (`X-OpenCode-Capabilities`, pembuka eksplisit yang memicu `session/load`) hanya dihitung untuk lingkup penuh: GET dengan token tidak pernah memuat session (di agent satu-session itu mematikan turn lain).
- **SSE untuk token:** hanya `{type, sessionID}` tanpa muatan, dan hanya untuk session yang sudah di-`mark`; yang lain tidak dikirim sama sekali. Terukur: judul session pengguna, judul delegasi yang diganti dan teks prompt tidak muncul di aliran token.
- **Plafon mode (H1)**, `<data>/acp-bridge/delegate-policy.json` (dibaca tiap permintaan, jadi suntingan berlaku seketika; hanya pengguna yang menyuntingnya): `{"version":1,"max_mode":{"devin":"accept edits","omp":"default"},"allow_modeless":{"pi":false}}`. Tanpa berkas: Devin sampai `accept edits` (boleh: `plan`, `ask`, `accept edits`; tidak pernah `auto` atau `bypass permissions`), omp sampai `default` (`plan`, `default`), agent tanpa mode (Pi, yang tidak pernah bertanya sebelum menulis atau menjalankan shell) ditolak kecuali `allow_modeless`. Dipaksakan **di jembatan** untuk lingkup delegasi: pada `POST /api/session`, `…/agent`, `…/model` dan juga pada `…/prompt` (mode yang berlaku saat itu, mis. yang dinaikkan pengguna di app, ditolak untuk token). Pelanggaran → **403** dengan pesan yang menyebut berkas yang harus disunting. `/api/info.acp.delegate` memuat `{allowed_modes, modeless_allowed, policy_file}`. Di sisi MCP: `mode` eksplisit dan mode peran divalidasi, `list_agents` hanya menampilkan mode yang diizinkan (`delegation.allowed`, `why`), `roles` menandai peran yang melewati plafon. Terukur: `bypass permissions`, `auto` (juga id mentah `smart`, `bypass`) lewat token → 403 saat buat dan saat ganti; pengguna (password) menaikkan ke bypass di app → `prompt` dari token 403; Pi ditolak sampai `allow_modeless` diisi.
- **Token hanya menandai session buatannya sendiri (M9):** `create` dengan token menandai `Meta.delegable`; `mark` dengan token pada session lain (mis. session kosong yang dibuka pengguna) → 403.
- **Rekor mark** hingga 64 KB (M1; hash berkas kotor dipendekkan 12 heks, maks 200 berkas).

### 16.3 `endpoint.json`

`<data>/acp-bridge/<agent>/endpoint.json` = `{port, token, name, title, bridge_version, delegate_api, one_session}`: ditulis atomik (tmp lalu rename, 0600 di Unix) **setelah** `http::serve` berhasil; dihapus saat `quit` hanya bila tokennya masih milik jembatan itu. Terukur: SIGTERM ke app → ketiga berkas hilang; `kill -9` pada jembatan → berkas tersisa, dan `--acp-mcp` menganggap jembatan itu tidak ada (keaktifan dicek lewat `GET /api/info` ber-token yang `acp.agent`-nya cocok); plugin menyalakan jembatan lagi dengan port dan token baru (±1,5 detik) dan proses `--acp-mcp` yang sama menemukannya lagi. `delegate_api` (bilangan bulat, sekarang 1) menggantikan `bridge_version` untuk pengecekan versi, karena versi kedua crate tidak berhubungan; `bridge_version` ikut dicetak di pesan. `/api/info.acp` memuat `one_session` dan `delegate_api`.

### 16.4 `POST /acp/delegate/mark`

Body `{sid, title, record}`: `Meta.delegated = record` (objek ≤ 16 KB, disimpan di peta session), judul menjadi `⇢ <title>` dan tetap ber-`⇢` setelah `session_info_update` dari agent dan penyegaran daftar (`Meta::titled`, dipakai `rename` dan `merge_listed`). Terukur: Devin mengganti judul menjadi "Create hello.txt with the text hi" dan app menampilkan "⇢ Create hello.txt with the text hi". `GET /acp/delegate/:sid` mengembalikan `record` (dasar untuk menyambung ulang setelah MCP di-restart: `wait`/`result` dari proses MCP baru bekerja).

### 16.5 Perilaku server MCP (`crates/acp-mcp`, `opencode-desktop --acp-mcp`)

- Bentuk: JSON-RPC per baris di stdio; satu event loop, tiap panggilan tool di thread sendiri; kegagalan tool = hasil `isError`; `notifications/cancelled` mengakhiri penantian dan tidak dijawab (terukur: tidak ada jawaban dan server tetap melayani); progres dikirim tiap ±10 detik hanya bila ada `progressToken` (terukur: dua notifikasi dalam 25 detik); stdin EOF → keluar. stdout hanya berisi MCP (diperiksa: setiap baris dari bytes pertama bisa di-parse).
- Env: `ACP_MCP_WAIT_SECONDS` (bawaan 50), `ACP_MCP_ROLES` (berkas peran lain; bawaan `~/.config/opencode/agent-roles.json`), `--data-dir <folder data app>`, `RUNE_DIRS_ROOT`.
- **Status** diturunkan dari jembatan, bukan diingat: id prompt delegasi di transkrip lalu pesan `idle` ber-`outcome` (`succeeded` → `idle`, `interrupted` → `stopped`, lainnya → `failed`); izin menunggu → `needs_permission` dengan `{tool, summary}`; prompt masih di inbox → `queued`, hilang dari inbox dan transkrip → `stopped`. `reply` = teks sesudah tool terakhir; `changed_files` dan diff dari git terhadap `HEAD` dan hash berkas kotor saat mulai (berkas kotor yang tidak berubah tidak dihitung); folder non-git memakai diff per turn jembatan (melewatkan perubahan lewat shell).
- `delegate`: urutan efek `Validate → Prepare → Create → Mark → Configure → Verify → Prompt → Watch`. **Mark dipindah ke sesudah Create** (rencana: sesudah Verify) supaya token bisa dibatasi ke session yang sudah ditandai. Pilihan diverifikasi lewat `GET /api/session/:id` (`model.id`, `model.variant`, `agent`); tidak cocok + `strict` → error tanpa prompt (terukur: effort `turbo` → "effort: asked for turbo, the session runs medium"), `strict:false` → jalan dengan `warnings`. Pi/`one_session` yang sibuk ditolak kecuali `force` (terukur). Id session (`ses_`) dan id prompt (`msg_`) dibuat sendiri, jadi mengulang itu idempoten.
- **Daftar effort jembatan satu untuk semua model** dan mengikuti model yang terakhir dilihat (omp: `off,auto,low,…` berganti antar pembacaan). Karena itu effort **tidak** ditolak sebelum dikirim; verifikasi sesudah pilihan yang memutuskan. Pilihan yang valid untuk model-nya tetapi tidak ada di daftar jembatan itu akan ditolak jembatan (`want` membuangnya) dan tertangkap verifikasi. Daftar per model di `/api/model.variants` jadi catatan Fase 2.


### 16.6 Perbaikan review (Mythos 5.2) dan perilaku MCP yang berubah

- **Status** (`acp-mcp/status.rs`): selesai = id prompt ada di transkrip, lalu `idle` ber-`outcome`; **bila run langsung lanjut ke prompt berikutnya tanpa `idle` (`prompt.rs`), hasil diambil dari akhir pesan asisten turn itu** (`finish: stop` → `idle`, error `aborted` → `stopped`, error lain → `failed`). Transkrip dibaca per halaman (`cursor.next`, sampai 20 halaman) sampai prompt ditemukan; prompt yang tak ada di transkrip maupun inbox → `stopped` (ditarik sebelum terkirim). **`unreachable`** adalah state tersendiri (jembatan tidak menjawab; session belum tentu gagal), dan pesan "timeout" dibedakan dari "tidak ada jembatan".
- **Klien HTTP:** satu agent ureq per jembatan (koneksi dipakai ulang), dari `net_trust::agent_config_for` (basis `http://` tidak membaca toko sertifikat), `max_redirects(0)`, tanpa proxy; tiap panggilan memotong timeoutnya ke sisa waktu persiapan; SSE memakai `timeout_per_read` (bukan batas badan, yang memutus aliran tiap 45 detik). `create` mengulang pada `Failure::Http{503}` dengan id yang sama.
- **`delegate`:** state machine membawa datanya di tiap fase (`Plan` → `Job`); `cancel` dicek sebelum prompt; tiap galat setelah `create` menyebut id session yang tertinggal ("dibuat dan dibiarkan tanpa prompt"); worktree yang dibuat tetapi belum dipakai dibuang bila gagal sebelum prompt, selain itu disebut di pesan. `max_parallel` dihitung dari daftar delegasi **jembatan** (`GET /acp/delegate`) yang sedang berjalan, di bawah mutex yang dipegang dari validasi sampai prompt terkirim (terukur: tiga delegasi serentak untuk peran dengan `max_parallel: 2` → tepat satu ditolak). Berkas peran proyek dicari dari folder sampai puncak repo; `agent` eksplisit tetap menghormati `enabled: false`. Agent satu-session: gagal-tertutup bila `api/session/active` tak terbaca.
- **Git** (`git.rs`): hapus berkas dilaporkan (`deleted`), berkas kotor di titik dasar yang kembali ke `HEAD` dilaporkan (`reverted`), pemotongan `changed_files`/diff/`base.more` muncul di Status (`changes_note`, `diff_files_omitted`), `status --no-renames`, tanpa `split_at` di batas karakter, `GIT_LITERAL_PATHSPECS=1`.
- **MCP:** batch (larik JSON) dijawab `-32600`; `tools/list`/`tools/call` sebelum `initialize` dijawab `-32002`; baris non-UTF-8 menjadi parse error (bukan akhir koneksi); panggilan yang threadnya gagal dibuat tetap dijawab; `--data-dir` dan `ACP_MCP_ROLES` relatif dijadikan absolut saat start. `Guard.delegate` berupa `Option`; berkas `endpoint.json.tmp` dihapus lalu dibuat `create_new` 0600.

### 16.7 Fase 2: follow_up, izin, stalled, worktree, review, Pi

- **`follow_up {session_id, message, wait_seconds?}`:** prompt baru masuk inbox; turn yang berjalan (atau menunggu izin) selesai dulu, jadi Status awalnya `queued`, lalu turn barunya. Terukur: turn tertahan izin, `follow_up` → `queued`; setelah izin disetujui di app, turn pertama selesai tanpa `idle` di antaranya dan turn kedua menjawab "second" (`wait` dan `result` mengikuti prompt terbaru).
- **`needs_permission`:** `permission = {tool, summary, resources, asked_at, metadata?}` dan `waiting_since` / `waiting_seconds` (`GET …/permission` jembatan menambah `askedAt`). **`stalled`:** berjalan atau menunggu izin lebih lama dari `max_runtime_minutes` peran → `stalled` dengan catatan; **tidak pernah menghentikan** turn (terukur: peran dengan 1 menit, izin dibiarkan, lalu `stalled`). Progres: tiap ±10 detik berisi id ringkas dan state tiap session.
- **Rekonstruksi setelah MCP di-restart:** proses MCP baru (tanpa memori) memanggil `wait`/`result`/`follow_up` pada session lama: rekor dari `GET /acp/delegate/:sid` (peran, titik dasar, id prompt awal, worktree, tugas), prompt terbaru dari transkrip/inbox, izin dari jembatan. Terukur: `stalled` lalu `needs_permission` → izin disetujui di app → `idle` dengan diff git, semuanya dari proses baru.
- **Worktree (`worktree: new`, §3b):** `git worktree add -b delegate/<slug>-<6 heks> <repo>.worktrees/<slug>-<6 heks> HEAD`; berbasis `HEAD` (perubahan belum di-commit dan berkas yang di-ignore tidak ada; ditulis di `worktree_note`); folder kerja = lokasi yang sama di dalam worktree. Perubahan agent ada di branch itu **hanya bila di-commit**: kalau tugasnya tidak menyuruh commit, orchestrator meng-commit sendiri di worktree sebelum merge (dicantumkan di `worktree_note`). Merge dilakukan orchestrator/pengguna. **`worktree_remove {session_id | path}`** menolak bila session masih berjalan, bukan worktree buatan server ini (di bawah `<repo>.worktrees/`, branch `delegate/` atau terlepas), kotor, atau branch belum ter-merge ke `HEAD` repo; menghapus worktree dan branch yang sudah ter-merge. Terukur: dua implementer paralel di worktree masing-masing (tree utama tidak tersentuh), penolakan kotor / belum merge / di luar, lalu setelah merge keduanya terhapus beserta branchnya.
- **Sandbox di jembatan:** `record.worktree = {path, parent, branch}` pada `mark` membuat worktree itu **sandbox** proyek induknya: `/api/project` induk memuat `sandboxes: [worktree]` (hanya folder yang masih ada), baris proyek worktree hilang, `GET /api/worktree?projectID=<induk>` mengembalikan `[{directory}]` (tanpa `strategy`, supaya Settings tidak menawarkan penghapusan lewat app), `/api/location` untuk worktree menjawab proyek induk, dan `projectID` session = induk (sesuai `crates/opencode-kit/src/project.rs`: `parse_project` mengisi `set_project_sandboxes`, `parse_worktrees` membaca daftar). Dipulihkan dari peta saat boot (`restore_sandboxes`). **Terukur** lewat jawaban jembatan (jembatan mandiri, password diketahui); **tidak** terukur di UI: Drive tidak bisa membuka pohon proyek server ACP, dan daftar session Home menampilkan session worktree dengan nama foldernya (seperti session lain). Catatan: session dari riwayat Devin yang `cwd`-nya worktree tetapi tidak punya rekor delegasi di peta jembatan ini tampil sebagai proyek tersendiri.
- **`review {target_session, role?, focus?, wait_seconds?}` (§3c):** reviewer berjalan di **worktree terlepas sekali pakai** (`git worktree add --detach`) pada commit hasil kerja, atau, bila belum di-commit, pada **commit snapshot** seluruh tree (indeks sementara, tree/indeks/stash asli tidak berubah). Sidik jari kedua tree (`HEAD` + hash tiap berkas kotor) dicatat sebelum review dan dibandingkan di Status → `reviewer_modified`; worktree sekali pakai yang bersih dihapus sesudahnya, yang berubah dibiarkan (`review_worktree`). Reviewer adalah delegasi biasa: peran/mode/model diperiksa seperti lainnya, termasuk plafon. **Terukur** (omp, Opus 5.5, mode `plan`): temuan kembali sebagai `reply`, `reviewer_modified: false`, worktree sekali pakai terhapus, tree utama sama (status dan HEAD); omp meminta izin shell untuk `od -c hello.txt; git status --short` dan itu disetujui di dock. **Deteksi** (peran uji `reviewer` omp mode `default` lewat `ACP_MCP_ROLES`, diminta menulis): `reviewer_modified: true`, dan reviewer memang menulis `reviewer-wrote2.txt` di repo asli (di luar cwd-nya), kedua tree dibandingkan sebelum dan sesudah, jadi tulisan di luar cwd pun terlihat (yang berubah di sini adalah tree target dan worktree sekali pakai). Ini membenarkan rancangan: mode bukan penjaga.
- **Pi (`one_session` + `force`):** Pi butuh `allow_modeless` di berkas kebijakan; sibuk → ditolak tanpa `force`; `force: true` membuka session dan turn Pi yang berjalan berakhir `failed` ("Pi runs one session at a time: opening another session stopped this one"). Terukur dengan Pi asli.
