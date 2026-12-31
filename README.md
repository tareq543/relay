# Relay

A Windows x64 app that connects 16 AI providers, including local Ollama and the installed OpenCode and Antigravity CLIs, to T3 Code.

Relay is built exclusively for [T3 Code](https://t3.codes/docs/providers-acp). Use the Relay window to add keys, set their fallback order, and select which models you want in T3 Code. **Save to T3 Code** registers Relay as a local ACP provider, so you can pick Relay and a model when you start a new thread. API keys are encrypted on your device with Windows DPAPI and stored in a local vault. OpenCode and Antigravity use the sign-in already stored by their installed CLIs instead of a Relay key. The T3 Code settings JSON holds the Relay command and selected models. T3 Code launches Relay in the background to send requests directly to the selected provider or CLI.

## Use

1. Download `Relay-Windows-x64.zip` from [GitHub Releases](https://github.com/tareq543/relay/releases/latest) and extract it into a permanent folder. Open T3 Code once, then open `Relay.exe`. The app includes its WebView2 loader. Its interface requires the [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/).
2. Pick a provider. Paste one key and click **Add key**. Repeat for fallback keys. For Cloudflare enter `ACCOUNT_ID:API_TOKEN`. For Ollama start the local server and install a model such as `ollama pull qwen3:8b`. No key is needed. Move a key up to change priority. OpenCode and Antigravity also need no Relay key: install and sign in to their CLIs (`opencode auth login`, `agy login`), then open their tab in Relay and check the models to expose.
3. Check the models to expose. Click **Save to T3 Code**. Close the settings window.
4. Start a new T3 Code thread and select **Relay** and your model. Restart T3 Code if its picker has not refreshed. Existing ACP processes keep their original configuration.

   For models with adjustable reasoning, select an **Effort** level in the composer. Available levels depend on the model. **Default** uses the provider's normal setting.

### OpenCode accounts

The **OpenCode** tab lists the accounts signed in to the installed OpenCode CLI. Relay keeps the active account while it has quota. When OpenCode reports a usage or quota limit, Relay records that account as exhausted, switches the CLI to the freshest remaining account and continues the same T3 Code turn automatically. If the failed account had not produced any output yet, Relay retries the original prompt; if partial work was already streamed, Relay resumes the session and asks the new account to continue from where it stopped, so T3 Code neither stops the turn nor asks you to send `continue`. Accounts that have never run out come first, then the account that ran out longest ago; the most recently exhausted account is avoided. Records expire after 12 hours. Use **Switch** to choose an account manually (which clears its exhaustion record), or **Reset exhausted-account memory** to clear all records. Relay stores only account labels and exhaustion timestamps in `%LOCALAPPDATA%\Relay\opencode-accounts.json`; OpenCode's tokens stay in OpenCode's own credential store and are never exposed by Relay.

### Antigravity sign-in

The **Antigravity** tab shows the signed-in Google account and remaining usage buckets. **Re-authenticate** signs out of the current account, starts `agy login --no-browser`, opens the Google sign-in page in your browser so you can choose an account, and shows an authorization-code bubble in Relay. Paste the authorization code or full callback URL into the bubble; Relay passes it to the CLI and confirms the new sign-in. If a prompt fails because Antigravity sign-in expired or a usage limit was reached, Relay returns instructions to open Relay and re-authenticate or wait for the limit to reset.

With an Antigravity model selected under **Relay**, submit `/usage-limit` to see usage in T3 Code, or open Relay's **Antigravity** tab to see the usage bars without sending a message.

Save writes a Windows DPAPI user-encrypted vault to `%LOCALAPPDATA%\Relay\vault.bin`. Only the executable path, argument and selected model IDs go into the local provider configuration under `%USERPROFILE%\.t3\userdata\settings.json` (respects T3CODE_HOME). The first edit creates settings.pre-relay.json alongside it. Saving from a moved copy updates Relay's registered executable path. If needed, manually add a local ACP command in T3 Settings → Providers → Add provider → Show more. Choose Relay.exe with the one argument `acp`.

Use **Deactivate** on a provider page or in **Settings** to stop fetching models for that provider. Save to remove its models from T3 Code. Its API keys and model selections stay in the vault, and **Activate** restores the selection after saving. In **Settings**, **Delete all keys** asks for confirmation before clearing the API keys. Save to apply the deletion.

## Skills

Relay's **Skills** tab stores reusable slash commands in `%LOCALAPPDATA%\Relay\skills.json` and can assign default skills globally, per provider or per model. It also discovers Agent Skills from `%USERPROFILE%\.agents\skills` and from `.agents\skills` in the active T3 Code thread's working directory and its parent directories. Closer directories take precedence over more distant directories and the user directory when skill names collide. Every folder containing `SKILL.md` is one skill; its subfolders (`references`, `scripts`, `assets`, `agents`, ...) stay attached as branches instead of becoming separate skills. Each discovered skill has an **On/Off** toggle in the Skills tab; disabled skills are hidden from T3 Code's slash menu, invocation and default selectors, and the disabled paths are stored in `skills.json`.

Invoke a skill as `/name`, a branch as `/name branch` (for example `/audio-design references` or `/video-styles bold-poster`), or a grouped skill as `/godot godot-audio`. Branch content is read from the skill folder when invoked and included in the prompt up to a size limit. The agent receives a catalog of enabled external skills and can read a relevant `SKILL.md` and its references on demand. Discovery refreshes before each prompt; reopen Relay to refresh the Skills tab. Custom Relay skills remain available through slash commands and defaults.

Closing the Relay window exits the settings app. T3 Code manages its own Relay ACP process and can close it when a session becomes idle, then launch it again for the next prompt. Relay stores the session state under `%LOCALAPPDATA%\Relay\sessions` with Windows DPAPI so prompts can resume after the process exits.

## What runs

Relay fetches live catalogs on startup, key changes and refresh for providers with discovery. It checks Ollama when you open its tab. Cohere, Z.ai, BigModel and Cloudflare use preset lists and check credentials on first use. A separate headless instance handles newline-delimited JSON-RPC on stdin/stdout when launched by T3. It exits on EOF. T3 controls the lifetime of the connection and can probe providers or keep sessions open. Text history and per-key cooldowns are held in memory for that process. There is no MCP client. Image attachments are forwarded as vision input to vision-capable models: API providers receive OpenAI-compatible data-URL image parts in the user message, while OpenCode and Antigravity receive the image blocks through their ACP prompts. Text-only models may reject image input.

Requests go directly to the selected provider. On authentication failures, rate limits, temporary server errors or connection failures, Relay retries the same request with the next key in order. It honors numeric Retry-After up to one day, otherwise waiting 30 seconds before reusing a failed key. Shared account/project limits may affect every key. Timeouts can cause duplicate provider-side processing. Ordinary request errors stop immediately.

OpenCode and Antigravity are proxied through the CLIs' ACP servers (`opencode acp` and `agy acp`). Relay discovers each CLI's models and per-model effort levels by opening a temporary ACP session and caches the result for 24 hours in `%LOCALAPPDATA%\Relay\cli-catalog.json`; **Refresh** re-discovers the catalog live. Relay maps T3 Code's model and effort configuration onto the CLI session, forwards streamed updates (including prompt image blocks), and forwards CLI permission requests using T3 Code's allow/deny contract. Each CLI keeps its own conversation state while the Relay process is running; the headless Relay process exits when T3 Code closes its stdin. OpenCode account fallback and Antigravity quota/auth failures are handled per turn as described above, including automatic single retries after a CLI process exits unexpectedly.

The model can request PowerShell commands. Relay sends each command to the ACP client for permission. Review the full command and use T3's approval mode. If T3 grants permissions automatically, commands can run with your Windows privileges. Commands are not sandboxed and returned output goes to your selected provider. DPAPI protects stored data from other accounts, not programs running as you.

## Model policy

By default, where discovery is available, live model IDs are intersected with the conservative list in src/providers.rs. Where available, turn off **Free-tier models only** to see the full catalog for a provider. Turning the filter back on removes paid or unverified models from the selection. Save to apply the selection in T3 Code. New models need a reviewed allowlist update. Eligibility does not establish account pricing, remaining quota or regional availability. Use only free-tier projects without paid billing. No prompt is needed to fetch the catalog.

- [Google](https://ai.google.dev/gemini-api/docs/pricing) includes Gemini Helium and Hydrogen when returned.
- [TokenRouter](https://www.tokenrouter.com/models/deepseek/deepseek-v4.1-flash-1214-free/) permits only deepseek/deepseek-v4.1-flash-1214-free.
- [APInex](https://apinex.bond/overview) uses its OpenAI-compatible API. The free-only catalog includes selected APInex free model IDs; turn off **Free-tier models only** to view its full live catalog. APInex access and free allowance depend on your account.
- [Direct DeepSeek](https://api-docs.deepseek.com/quick_start/pricing/) has no verified free inference model in this release. Its keys and discovery remain separate.

### Additional free options

Use a free account or trial key. Paid accounts may be billed for the same IDs. Only send data you are permitted to share with the selected service and any downstream providers.

- [Groq](https://console.groq.com/docs/rate-limits) and [SambaNova](https://docs.sambanova.ai/docs/en/models/rate-limits) offer rate-limited free plans.
- [OpenRouter](https://openrouter.ai/openrouter/free) and [Kilo](https://kilo.ai/docs/getting-started/using-kilo-for-free) route to free models. Providers may log prompts or use them for training.
- [NVIDIA Build](https://build.nvidia.com/nvidia/nemotron-3-ultra-550b-a55b) offers a trial endpoint. Keep confidential data out of trial requests.
- [Cohere](https://docs.cohere.com/v2/docs/rate-limits) offers limited trial keys for evaluation.
- [Z.ai](https://docs.z.ai/guides/overview/pricing) and [BigModel](https://docs.bigmodel.cn/cn/guide/models/free/glm-4.7-flash) offer GLM Flash. Each requires its own key.
- [Cloudflare Workers AI](https://developers.cloudflare.com/workers-ai/platform/pricing/) includes a daily allocation. Use a 32-character account ID followed by a colon and a Workers AI API token.
- [Ollama](https://docs.ollama.com/api/openai-models) serves installed models at `127.0.0.1:11434`. The default list covers common local Qwen, GPT-OSS and Llama tags. The full catalog can include cloud models.
- OpenCode and Antigravity are backed by their installed CLIs and account sign-ins. Relay lists the models and effort levels those CLIs advertise; the API-key free-tier allowlist is not applied to them. Usage limits, free allowances and available models depend on the signed-in CLI account. Relay falls back to a static preset list (`opencode/deepseek-v4.1-flash-free` and other observed free models; `gemini-helium` and `gemini-4-hydrogen` for Antigravity) until the first live discovery succeeds.

## Development

Install stable Rust, Visual Studio Build Tools with the **Desktop development with C++** workload, and a Windows SDK. Run the following in an **x64 Native Tools Command Prompt** from the repository root.

```powershell
rustup target add x86_64-pc-windows-msvc --toolchain stable
cargo +stable test --locked --release --target x86_64-pc-windows-msvc
cargo +stable build --locked --release --target x86_64-pc-windows-msvc
powershell -NoProfile -ExecutionPolicy Bypass -File smoke.ps1 -Executable target\x86_64-pc-windows-msvc\release\relay.exe
```

The MSVC build links the WebView2 loader statically. The smoke test uses a temporary encrypted vault with dummy keys and exercises the ACP executable offline, including the OpenCode and Antigravity model and effort metadata. The ignored `discovers_live_cli_catalogs` test checks live ACP model and effort discovery when both CLIs are installed and signed in (`cargo +stable test -- --ignored`).

The local GNU build uses `cargo-gnu.ps1`, the stable GNU Rust toolchain, and LLVM-MinGW in the directory configured by the script. It also requires the x64 `WebView2Loader.dll` from the WebView2 SDK in `assets/` at build time. The GNU build embeds the DLL and extracts it to the Relay folder under `%LOCALAPPDATA%` when the GUI opens, and writes the release executable to `target\release\relay.exe`.

## Releases

GitHub Actions builds and tests the Windows x64 MSVC executable on pushes to `main` and on pull requests. Pushing a version tag such as `v1.0` also publishes the tested Windows ZIP to GitHub Releases.

## License

Relay source code is available under the [MIT License](LICENSE). Third-party components retain their own licenses.
