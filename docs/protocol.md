# FileMaster protocol v2

## Identity and transport

All peers serve HTTPS over TCP/IPv4, default port 39871. Every connection requires a client certificate and a valid TLS handshake signature proving ownership of its private key. `device_id` is the lowercase SHA-256 digest of the leaf certificate DER. A generated device identity persists in the application data directory; the private identity file is mode 0600 on Unix. The application does not load remote HTML into the desktop webview.

Peers accept self-signed certificates only to discover identity and run device pairing. Application 0.5.0 requires a persistent grant bound to the actual TLS certificate for every text, transfer and remote-control operation. New devices use the six-digit code generated locally on the recipient. The obsolete receive switch is not an authorization mechanism.

Every outbound transfer connection pins the certificate learned from the initial hello. Heartbeats and send-time checks also pin the identity selected by the latest manual connection; a changed certificate removes Ready and cannot silently replace the recipient. A deliberate manual connection can discover a new identity, which still requires pairing. A changed certificate cannot take over an existing task. Authenticated task ownership comes from TLS, never a claimed JSON field. Automatic hello metadata exchanges the device name and actual listening port; the network source IP supplies the host address. A bounded cache of known endpoints helps resume after address changes and is not an admission whitelist.

## Interfaces

| Method and path | Meaning |
| --- | --- |
| `GET /v2/hello` | Product, device name/id, app version, minimum peer app version, supported protocol versions and capabilities |
| `POST /v2/hello` | Automatically exchange hello and actual listener port; advertised identity must match TLS identity |
| `POST /v2/transfers` | Idempotently create/preflight a transfer manifest |
| `GET /v2/transfers/{id}` | Read receiver-authoritative state after disk reconciliation |
| `PUT /v2/transfers/{id}/chunks/{file_id}/{index}` | Upload one binary block; returns compact state/confirmed-byte acknowledgment |
| `POST /v2/transfers/{id}/complete` | Verify and publish all files; idempotent completion receipt |
| `POST /v2/transfers/{id}/control` | JSON `action`: `pause`, `resume`, or `cancel` |

`PeerHello` separates application and protocol versions. v2 requires product `FileMaster`, protocol `2`, app version ≥ `0.5.0`, satisfaction of the peer's minimum version, and `resume-sha256`, `directories`, `mutual-tls`, `device-pairing-v1` capabilities. Ready requires a compatible, reachable peer with authorization on both ends. The obsolete `receive_enabled` Hello field is always true; it does not grant access. Read-only `GET /v1/hello` returns current metadata so older clients can report incompatibility; old anonymous transfer and password remote-control fallbacks are not available. Both endpoints must upgrade for transfers.

A create request includes the manifest and automatic sender hello metadata, but only an already paired identity may call the transfer routes. The receiver checks authorization, certificate identity, protocol compatibility, input limits and task ownership. Existing v1 SQLite records and certificate identities remain readable.

`TransferManifest` contains a canonical UUID, `chunk_size=8388608`, total bytes and entries. Every entry has a canonical UUID, slash-separated relative path, `file`/`directory` kind and size. Files contain a whole-file SHA-256 and ordered chunk hashes; empty files have an empty chunk list. Directories are explicit entries. Local source paths are never included in the wire manifest.

Metadata and block request bodies are bounded at 8 MiB. Create/control JSON bodies must arrive within 15 seconds; body rejection closes the connection so incomplete requests release their TLS slots. This deadline does not include directory initialization or file verification after receipt of the body. Protocol response reads are bounded at 32 MiB. A peer admits at most 128 TLS connections and four concurrent block request bodies. Automatic endpoint metadata is limited to the latest 256 identities, and the outgoing client cache holds at most 128 identities. Sender block buffers are independently bounded globally to four. Per-task receiver locks are weakly registered and reclaimed on lookup after their running/waiting operations end, including failed requests for unknown IDs. IDs, paths, counts, hashes and total bytes are validated before writing data.

## Durable transfer state

The sender records the original manifest and local source paths; the receiver records its task directory, verified block map and published file IDs. SQLite uses WAL and FULL synchronous mode. Static manifests are stored separately from changing task state to reduce write amplification. Fresh tasks first persist a preparing record, making a crash during directory initialization recoverable.

Desktop and headless service startup must acquire an exclusive filesystem lock for the application data directory before opening SQLite or recovering tasks. A second instance using that directory is rejected without changing task state, settings or identity. The database owner retains the lock while any shared service component is still using it; different data directories remain independent. The lock file is retained across exits, and the operating system releases its lock when the owning handles close.

For each block: validate its index/length/hash → write the same-volume `.filemaster-partials/<file UUID>.part` file → sync the file and directory → commit the block receipt in SQLite → acknowledge. Duplicate blocks with identical valid contents are safe to retry and are counted once. A database transaction alone is not considered proof that the separate file is durable.

Recovery rechecks on-disk blocks and returns only those matching the original manifest. The sender first queries receiver-authoritative state, recovering completed receipts or finishing already received data without opening old source paths. When blocks are still missing, it verifies the original source contents before uploading and checks each block again when read. If those sources changed, the old task fails rather than mixing versions. The sender requests only missing blocks. A receiver still in preparing state is initialized through an idempotent create replay.

Completion verifies whole-file SHA-256 and publishes through an atomic no-replace operation within the same volume. Recovery handles a completed rename whose database update was interrupted, and refuses to overwrite a subsequently edited published file. The sender reports success only after a completion reply or a later authoritative completed status.

Recovery and first completion also restore and validate every declared directory, including empty directory trees. Missing directories are recreated safely; a file, link or reparse point occupying a directory path rejects the operation. Replaying an already completed receipt does not recreate directories that the user subsequently removed.

States: preparing, queued, transferring, paused, waiting, verifying, completed, failed, cancelled. Process restart pauses unfinished tasks. Network interruption retries automatically while the process is running; a receiver-side pause is not silently overridden by automatic reconnect. Explicit resume authorizes continuation. Cancellation deletes only known uncompleted partial files and retains published files; offline cancellation is reconciled when the peer becomes reachable. The sender persists an uncertain-create marker before dispatch and retains cancellation retries across a missing-task response while an earlier create may still arrive. The worker retries cancellation on exit; uncertain creates and cancellation intents survive process restart.

If an unfinished receiver task's directory has already been removed or moved, cancellation can still persist a terminal receipt and become eligible for history clearing. Only a confirmed missing path permits this shortcut; permission errors and substituted links must not be treated as absence. The operation does not recreate the task directory or delete files at its former location.

## Paths and diagnostics

Paths must be relative, must have explicit parent directories, and cannot contain traversal, drive paths, reserved device names, invalid Windows characters, trailing dot/space, case/Unicode-normalization conflicts or the reserved staging-directory name. Existing links and reparse points are rejected before opening files or managing directories. Atomic no-replace publication prevents overwriting a concurrent target file.

Errors are returned with HTTP status and a short JSON/text explanation. UI keeps networking, compatibility, disk/permission and source-change errors visible. Public-IP lookup is independent of peer transport and can be disabled entirely.

## User-visible history

Current tasks and finished history are separate views of the same durable transfer records. Each task records creation time, last update time, and completion/failure/cancellation time when available, plus direction, peer name/address, sizes, file entries, final state, target directory and error. Legacy records retain an unknown completion time instead of inventing one.

History metadata is committed in the same SQLite transaction as task state. Local `clear_history` hides only completed, failed or cancelled records; explicitly selected active or nonexistent IDs reject the entire request. Clearing all history skips active tasks. Clearing is idempotent and does not delete source/received files, immutable manifests, completion receipts or offline cancellation retries. A repeated completion ACK keeps the record hidden and preserves its completion time. Explicitly resuming a failed task makes it visible as active work again. This is UI history clearing, not secure database erasure.

## Device pairing and text messages (0.5.0)

The local pairing window creates an in-memory uniform six-digit code. It expires after five minutes or after one successful pairing; refresh, cancellation and process exit invalidate it. A code permits at most five authentication starts, including abandoned handshakes. Source IPs are limited to five starts per minute, globally thirty, with bounded pending/source maps. Each challenge expires after thirty seconds or when the code expires.

Pairing uses opaque-ke 4.0.1, Ristretto255/TripleDH/SHA-512 and Argon2id (64 MiB, three iterations, one lane), with a separate pairing domain. Both actual TLS identities, challenge ID and code epoch are authenticated, preventing a two-TLS-connection relay from reusing the proof. The code is not sent, logged or persisted. Only a successful proof writes the authorization grant. The client durably records its authenticated pending confirmation before the final request; a lost final ACK can replay the same proof to obtain its durable receipt. Pending confirmation records bind the local certificate and the authorization epoch at proof verification. Revocation replaces that epoch and atomically removes the pending record; confirmation also atomically updates the grant and removes its pending record. An old receipt cannot restore authorization after revocation or a process restart.

| Method and path | Meaning |
| --- | --- |
| `POST /v2/pairing/start` | OPAQUE KE1, receive identity-bound challenge |
| `POST /v2/pairing/finish` | KE3 and endpoint metadata, persist grant and return receipt |
| `POST /v2/chat/messages` | Paired sender, UUID and nonempty UTF-8 text, at most 64 KiB |
| `POST /v2/remote/sessions` | Paired identity requests a host-enabled remote session |

Text is stored before acknowledgment. The uniqueness key is peer identity, direction and message UUID; identical retries return the existing result, conflicting content is rejected. Outgoing records not confirmed before process exit become retryable failures, never an automatic offline queue. Local drafts and unread counts are per device. Local text and transfer events receive a durable increasing sequence in the transaction that creates them. Conversation sorting and pagination use that sequence; timestamps remain display metadata. Existing records are backfilled deterministically because their original sub-second order was not recorded.

Conversation IPC returns a `read_through` sequence for the loaded page. The UI acknowledges only that sequence after presenting the page; later received events remain unread. Successful text-send IPC returns the stored message, so a retry updates its bubble even when it lies outside the latest page.

At first startup of 0.5.0, valid non-local identities from existing `known:` endpoints and task records are granted legacy text/transfer authorization in one SQLite transaction with a migration marker. Legacy authorization never permits remote control, including grants already migrated by an earlier 0.5.0 build: only an identity verified by the code-pairing exchange (`source=code`) may create or use a remote session. A fresh installation writes the empty marker. The migration is never repeated and authorization is bound to the current local certificate; new cache entries or revoked devices cannot become authorized on restart. Endpoint metadata and device-list persistence are separate from authorization.

The hello exchange includes `remote_authorized`, defaulting to false when absent. Clients require both local and peer code grants before starting remote control. Legacy peers can run the code exchange even though they are already Ready for text/transfers; the pairing client must not short-circuit based on that weaker authorization.

All transfer routes, including status/reconciliation, completion and control, and all outgoing protocol requests check current grants. A per-device read/write gate keeps revocation from returning while an already authorized file/text request is still active. Revocation stops further requests and pauses unfinished local work; re-pairing does not automatically resume it. Local history and files remain available.

## Paired remote desktop (0.5.0)

`remote-control-paired-v1` identifies the new remote session handshake. The host retains a separate disabled-by-default enable switch and requires the ordinary unlocked desktop and OS permissions. Upgrades retain the previous switch. Windows 10/11 x64 and macOS 13+ support hosting; macOS 12 supports controlling another device.

There is no password input or password authentication route. Existing native password credentials are inactive. Creating a session requires a current device grant plus the host enable switch and permission checks. The host reserves one of four sessions and returns a random 256-bit session token. WSS upgrades and session end require that token and the same client certificate. Tokens remain in Rust memory and are not exposed in URLs, browser storage or ordinary snapshots. A browser Origin is rejected. Authorization is checked during active operation; revoking a device ends its session and releases its held input without disconnecting other members.

| Method and path | Meaning |
| --- | --- |
| `POST /v2/remote/sessions` | Create a paired session; return ID, token and displays |
| `GET /v2/remote/sessions/{id}/frames` | Binary WSS picture stream |
| `GET /v2/remote/sessions/{id}/control` | JSON WSS input/control stream |
| `POST /v2/remote/sessions/{id}/end` | Revoke session and release input |

### Frames, control and cancellation

A host accepts at most four distinct TLS device identities. A controller has one
outgoing session and cannot simultaneously act as a host. Duplicate device
connections and a fifth controller are rejected without evicting existing members.
A host advertises `remote-control-collaboration-v1` in Hello. New controllers send
`x-filemaster-collaboration: 1` on the control WSS upgrade; only these connections
receive `Collaboration` and nonfatal `Notice` messages. Both endpoints must support the 0.5.0 paired remote handshake; the existing collaboration stream remains in use.

The optional `x-filemaster-device-name` session-creation header is bounded UTF-8 base64.
Names are sanitized display metadata, never authorization; participant IDs come
from TLS identities and addresses from the actual connection. `Collaboration`
contains `participants` with `id`, `name`, `address`, and `active`. Accepted remote
keyboard/mouse input and successful clipboard writes count as activity; watching,
display selection, release-all and clipboard reads do not. Activity is shown for
approximately three seconds (expiry is published by the one-second watchdog). The bounded
watch channel coalesces updates. No session token appears in these messages.
The controller sends a heartbeat every two seconds; ten seconds without a valid
heartbeat/pong revokes that session. Closing either stream or the viewer ends only
that member. Revoking a device ends only that device's session. Disabling remote control, losing desktop
permissions, locking/switching the system session or quitting ends all members. Reconnection requires a
new paired session request. Ordinary file transfer may continue concurrently.

A frame is a 16-byte big-endian header (`revision:u64`, `width:u32`, `height:u32`)
followed by a JPEG. Frames are limited to 8 MiB and at most 1920×1080, preserving
aspect ratio, JPEG quality 70 and a capture cadence of at most 15 FPS. The receiver
checks the JPEG's own SOF dimensions against the header. Capture/send is bounded
and the controller keeps one latest frame; old frames are not queued. A slow or
stalled stream times out. The local viewer pulls binary IPC frames independently
of its status polling (500 ms while connected, one second when idle). Shared
capture results are cached per display for one 67 ms capture interval, so
controllers on the same display reuse the JPEG without duplicating capture work.
On macOS, up to four independent ScreenCaptureKit streams preserve per-display
capture when viewers select different monitors. Idle/LRU eviction and geometry
changes stop only the affected stream; global permission loss or final cleanup
stops all streams. Binary IPC preserves the same header; the
viewer tags input with the revision of the frame it actually displayed, including
events waiting in its bounded queue.

Control messages are tagged JSON, limited to 128 KiB, with 128 queued outbound
messages and a maximum of 500 inbound messages per second. Pointer coordinates
are normalized inside the selected display, excluding letterboxing; display
metadata carries its desktop origin, logical/physical dimensions and scale.
Inputs carry the current display revision. Each member selects its own display. Display switching releases that member's held input
and must be acknowledged before the local viewer resumes input. Stale revisions
are discarded. Physical layout changes release affected members' held input and publish a new
revision before further input. The current display is retained when available;
unplugging it falls back to the primary (or first available) display. No available
display ends the session. Geometry is checked again before injecting input.

Only explicit keyboard codes, mouse movement/buttons, bounded wheel steps,
release-all, paste, monitor selection and text clipboard requests are supported.
Clipboard text is bounded to 64 KiB UTF-8 and is only read/written on user action;
there is no background clipboard synchronization. Paste injects the host OS's
paste shortcut after releasing that member's existing input. Input ownership is
tracked per member and key/button, with a global serialization gate. Shared holds
remain down until the last owner releases; unowned release events do nothing.
Paste is not queued behind another member's held keys/buttons: a negotiated
controller receives a nonfatal Notice and must retry after release, while a
legacy controller's conflicting paste is ignored. Mouse position, focus and clipboard remain shared OS resources;
there is no independent user desktop or cursor. Windows coordinates use the
whole virtual desktop and per-monitor DPI awareness. Unsupported/special secure
system input is not implemented. This release operates only in the current,
unlocked user desktop; it has no privileged service or login/UAC desktop access.

The main window closing still hides the application. Viewer closing revokes its
session. Blur releases only that member's held keys/buttons without ending the
session. A host's always-on-top activity window displays the connection count and
all currently active device names/IPs even while the main window is hidden; it
offers a disconnect-all action. The full roster is in the main remote page and
negotiated controller viewer.

Cancellation rejects further input from the removed member and releases its held
input while other members continue. Final host cleanup invalidates queued native
work, releases all held input and stops capture. A failed native input release
ends all host sessions before global cleanup, rather than retaining inconsistent
ownership. No images, keystrokes or clipboard text are written to history.

## Local attachments and screenshots

Attachment IPC accepts task and entry UUIDs, never arbitrary paths. Only ordinary files from a recorded outgoing selection or a completed, published receive task are eligible. Canonical ancestors and links are checked; hidden records and unfinished receives are not exposed. Exact files are dynamically allowed for the Tauri asset protocol, which supports HTTP Range for media playback. Inline image/media types are restricted; HTML/SVG are not rendered as active documents. Missing files remain visible as unavailable attachments.

macOS uses the system interactive region capture. Windows freezes raw monitor frames and opens a per-monitor selection overlay with physical-pixel crop bounds. Capture is independent of remote input permission. A screenshot is staged privately until preview confirmation, then committed to persistent attachment storage for sending and retry. Cancellation only removes the unconfirmed staging image.
