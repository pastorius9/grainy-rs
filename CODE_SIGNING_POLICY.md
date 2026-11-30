# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

**Status:** Windows signing is not active yet. The project is applying to the SignPath Foundation, and no release so far is signed. The statement above applies from the first signed release.

## Team roles

Grainy RS is maintained publicly at <https://github.com/pastorius9/grainy-rs> under the MIT License.

- **Committers and reviewers:** [`pastorius9`](https://github.com/pastorius9)
- **Approvers:** [`pastorius9`](https://github.com/pastorius9)

`pastorius9` is responsible for committing changes, reviewing any external pull requests (including changes to build scripts and GitHub Actions workflows), and manually approving every release signing request in SignPath.

## Signed artifacts

Release builds are compiled automatically from this repository's source code on GitHub-hosted runners (`.github/workflows/build.yml` and `tools/release/make_release.py`).

Once activated, the SignPath Foundation certificate will sign only the Windows 64-bit executables built from Grainy RS source code and packaged inside `GrainyRS-<version>-windows-x64.zip`:

- `GrainyRS/GrainyRS.exe` — the desktop application (compiled from `crates/grainy-app`)
- `GrainyRS/grainy-cli.exe` — the command-line renderer and merge tool (compiled from `crates/grainy-cli`)

What is **not** signed by the SignPath Foundation certificate:

- `GrainyRS/vcomp140.dll` — Microsoft's Visual C++ OpenMP runtime redistributable, copied unmodified from the runner's Visual Studio redistributable folder. It retains Microsoft's own Authenticode signature and is never re-signed by SignPath.
- Text and notice files in the ZIP (`LICENSE`, `THIRD_PARTY_NOTICES.txt`, `README.txt`).
- macOS releases (`GrainyRS-<version>-macos-universal.dmg`), which are signed separately on GitHub-hosted macOS runners with the project's self-signed macOS certificate (`tools/release/make_macos.py`).

Each published release archive also includes a `.sha256` checksum file alongside GitHub's release asset digest.

## Privacy policy

Grainy RS is a local-first photo editor. It includes no analytics, no telemetry, no advertising, and no automatic crash reporting. Original photo files are never modified and never leave your computer unless you explicitly ask an external AI program to inspect them through **Ask AI** or connect an external MCP client yourself.

Starting the desktop application with `GrainyRS.exe --offline` or setting `GRAINY_OFFLINE=1` (any non-empty value other than `0`) disables all outbound HTTP requests, external browser URL launches, external AI program launches, and the local MCP listener. The command-line program `grainy-cli.exe` is completely offline and makes no network connections.

### Summary of network activity

| Feature | User-initiated? | When it happens | Destination | Data sent |
|---|---|---|---|---|
| Update check | Opt-in on first launch, or manual | At most once every 24 hours on startup if opted in; when clicking **Check for Updates…**; or after an unclean exit (immediately if opted in, else after asking) | `api.github.com/repos/pastorius9/grainy-rs/releases/latest` (fallback: `/releases?per_page=20`) over HTTPS | HTTP headers only: `User-Agent: Grainy/<build-version>` and `Accept: application/vnd.github+json` |
| Self-update download | Yes | Only when clicking **Update Now** in the update dialog | `github.com/pastorius9/grainy-rs/releases/download/...` (following GitHub HTTPS redirects) | HTTP header `User-Agent: Grainy/<build-version>` only |
| In-app feedback | Yes | Only when clicking **Send** in **Send Feedback…** | Google Forms (`docs.google.com/forms/d/e/…/formResponse`) over HTTPS | Build version, typed message (up to 4,000 chars), one-line OS/CPU/GPU summary, random 5-character reference |
| Crash reports | No (feature absent) | Never | None | None |
| Ask AI (external CLIs) | Yes | Checking CLI login status when **Ask AI** opens; running a chosen CLI only after acknowledging the privacy notice and clicking **Send**; optional user-confirmed CLI install/login console | Local third-party CLI connects to Anthropic, OpenAI, or Google under your own account | Prompt, current folder/selection context, and library data the AI reads via local MCP (photos, paths, EXIF excluding GPS, edits, previews, contact sheets) |
| Local MCP server | Enabled by default for writable libraries (can be switched off) | While a writable library is open (unless disabled in Settings or offline mode) | Local loopback only (`127.0.0.1`); makes no outbound connections | Served only to authenticated local clients presenting the per-user 64-hex Bearer token |
| Web links | Yes | Only when clicking tutorial, download page, or Node.js download buttons | Opens default browser to `pastorius9.github.io`, `github.com`, or `nodejs.org` | Standard browser navigation |

### Detailed breakdown

#### 1. Update check and self-update

- **First run:** Grainy RS does not contact the network on first start. A release build asks once whether you want to turn on daily update checks (`Settings > Automatically Check for Updates`, stored in local `settings.json`).
- **When checks happen:** Only if you opted in (at most once every 24 hours at startup), when you manually choose **Settings > Check for Updates…**, or after an unclean exit (automatically if opted in, or only after confirming a prompt if opted out).
- **What is sent and where:** An HTTPS GET request (using the operating system's native TLS store, HTTPS-only) to `https://api.github.com/repos/pastorius9/grainy-rs/releases/latest` — and, if the latest release has no package for your OS, a fallback GET to `https://api.github.com/repos/pastorius9/grainy-rs/releases?per_page=20`. Only `User-Agent: Grainy/<build-version>` and `Accept: application/vnd.github+json` headers are sent; no user identifier, hardware information, or library data is sent.
- **Self-update download:** Runs only when you click **Update Now**. It downloads strictly from `https://github.com/pastorius9/grainy-rs/releases/download/<tag>/<asset>` (following GitHub's HTTPS redirects) with `User-Agent: Grainy/<build-version>`, and verifies both the exact byte size and the SHA-256 digest published by GitHub before unpacking or replacing files.

#### 2. In-app feedback

- **When it happens:** Strictly user-initiated — only when you open **Send Feedback…**, enter a message, and click **Send**.
- **What is sent and where:** An HTTPS POST (`application/x-www-form-urlencoded`) with `User-Agent: Grainy/<build-version>` to a Google Form (`https://docs.google.com/forms/d/e/1FAIpQLSd586uKnf3TmtV25wV0kthw_YwOiNHAIpXE8AbefLpSNaQXEw/formResponse`) containing three fields that are previewed in the dialog before sending:
  1. Build version (for example `rs-0.5.4`).
  2. The message you typed (up to 4,000 characters).
  3. A one-line system summary: operating system name and version, CPU architecture, graphics adapter name and GPU on/off state (if detected), and a random 5-character reference code (for example `#A7K3P`). The reference code is also stored locally in `settings.json` so future release notes inside the app can note when a submitted item shipped. No username, computer name, photos, or file paths are added automatically.

#### 3. Crash reports

Grainy RS sends **no** crash reports, stack traces, minidumps, or diagnostic telemetry. A local marker file (`running.json`) in Grainy RS's data folder detects whether the previous run closed abnormally so the next launch can start in safe mode (without automatically reopening the last photo) and offer to check GitHub Releases for a newer version as described above.

#### 4. "Ask AI" and external AI providers

Grainy RS does not embed AI API keys or call external AI HTTP endpoints directly. **Ask AI** is a user-initiated interface that launches third-party command-line AI tools installed locally by the user: **Claude Code** (Anthropic), **Codex** (OpenAI), or **Gemini CLI** (Google).

- **Opening Ask AI:** Checks whether each CLI is installed locally and checks sign-in status (running `claude auth status --json` or `codex login status` for installed CLIs, or checking local environment variables / `~/.gemini/oauth_creds.json` for Gemini CLI).
- **Sending a request:** Blocked until you acknowledge the in-app privacy notice and explicitly click **Send**. Grainy RS then runs your selected CLI as a local subprocess restricted to Grainy RS's local loopback MCP server. Your chosen CLI transmits your prompt, current view context (open folder path, selected photo IDs, active photo ID and filename), and whatever library information the AI reads via MCP tools — photo list, file names and paths, EXIF/camera metadata (**excluding GPS location**), develop settings, rendered previews (up to 1568 px), and contact sheets — to that CLI's AI provider under your own account and subscription.
- **Sign-in and installation helpers:** Clicking **Sign In…** launches the CLI's own login command in a console window you own; Grainy RS never reads or stores passwords or API keys. Clicking **Install…** for a missing CLI shows the vendor's exact official install command and only opens a user-owned console window to run it after you confirm (`https://claude.ai/install.ps1` or `.sh` for Claude Code, `https://chatgpt.com/codex/install.ps1` or `.sh` for Codex, `npm install -g @google/gemini-cli` for Gemini CLI, or `winget install OpenJS.NodeJS.LTS` for Node.js on Windows).

#### 5. Local MCP server

- **Local-only:** Yes. The built-in MCP HTTP server binds strictly to the loopback address `127.0.0.1` (`TcpListener::bind(("127.0.0.1", port))`, default port `47821`, or a random port in `40000–48999` if busy). It never listens on external network interfaces and initiates no outbound network connections.
- **When it runs:** Starts automatically when a writable library is open, unless you switch it off in **Settings > AI Connection (MCP)…** or run with `--offline` / `GRAINY_OFFLINE=1`.
- **Access controls:** Every request must be `POST /mcp` or `POST /mcp/stdio`, carry a per-user random 64-hex `Authorization: Bearer` token stored in your local settings, and pass strict `Host` (`127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`) and `Origin` header validation. The local stdio bridge script explicitly disables HTTP proxies and forwards only to `http://127.0.0.1:<port>/mcp/stdio`. If you manually configure an external AI desktop or CLI client to connect to Grainy's local MCP server, data that client reads is governed by that client's AI provider.

#### 6. Downloads, browser links, and offline components

- **No other automatic downloads:** Grainy RS never downloads machine-learning models, lens databases, map tiles, fonts, or camera profiles. Optional Windows ML subject/background masking loads only a local U²-Net ONNX model file supplied by the user (`GRAINY_U2NET_MODEL` or `U2NET_HOME`). The GPS map renders offline from the bundled Natural Earth 1:110m GeoJSON; GPS coordinates are never transmitted. The Lensfun lens database and fallback fonts are bundled in the binaries.
- **Local-only backup and tethering:** **Google Drive Backup** copies SQLite catalog snapshots only to a local folder you choose (such as a local Google Drive for desktop folder; Grainy RS itself makes no network connection). Tethered capture communicates only with a locally connected camera via `gphoto2` or Windows WIA.
- **User-clicked web links:** Only when you explicitly click the corresponding menu item or button (and disabled in `--offline` mode), Grainy RS asks the operating system to open your default web browser to `https://pastorius9.github.io/grainy/learn/` (web tutorial / help), `https://github.com/pastorius9/grainy-rs/releases/latest` (manual download page), or `https://nodejs.org/en/download` (Node.js prerequisite for Gemini CLI).

### Third-party privacy policies

When you choose to use the network-facing features above, the respective third-party services' privacy policies apply:

- **GitHub** (update checks, release downloads, manual download page): <https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement>
- **Google** (optional in-app feedback via Google Forms; optional Gemini CLI in Ask AI): <https://policies.google.com/privacy>
- **Anthropic** (optional Claude Code in Ask AI): <https://www.anthropic.com/legal/privacy>
- **OpenAI** (optional Codex in Ask AI): <https://openai.com/policies/privacy-policy>
- **SignPath** (code signing infrastructure for published Windows releases): <https://about.signpath.io/privacy-policy>

## Reporting signing or security issues

If you believe a signed Grainy RS binary violates this policy or the [SignPath Foundation Code of Conduct](https://signpath.org/terms), please open an issue at <https://github.com/pastorius9/grainy-rs/issues> or report it to SignPath Foundation via the reporting instructions on <https://signpath.org/terms>.
