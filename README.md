# Relay

A Windows x64 app that connects your Google, DeepSeek, and TokenRouter API keys to T3 Code.

Relay is built exclusively for [T3 Code](https://t3.codes/docs/providers-acp). Use the Relay window to add keys, set their fallback order, and select which models you want in T3 Code. **Save to T3 Code** registers Relay as a local ACP provider, so you can pick Relay and a model when you start a new thread. API keys are encrypted on your device with Windows DPAPI and stored in a local vault. The T3 Code settings JSON holds the Relay command and selected models. T3 Code launches Relay in the background to send requests directly to the selected provider.

## Use

1. Download `Relay-Windows-x64.zip` from [GitHub Releases](https://github.com/tareq543/relay/releases/latest) and extract it into a permanent folder. Open T3 Code once, then open `Relay.exe`. The app includes its WebView2 loader. Its interface requires the [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/).
2. Pick a provider. Paste one key and click **Add key**. Repeat for fallback keys. Move a key up to change priority.
3. Check the models to expose. Click **Save to T3 Code**. Close the settings window.
4. Start a new T3 Code thread and select **Relay** and your model. Restart T3 Code if its picker has not refreshed. Existing ACP processes keep their original configuration.

Save writes a Windows DPAPI user-encrypted vault to `%LOCALAPPDATA%\Relay\vault.bin`. Only the executable path, argument and selected model IDs go into the local provider configuration under `%USERPROFILE%\.t3\userdata\settings.json` (respects T3CODE_HOME). The first edit creates settings.pre-relay.json alongside it. If needed, manually add a local ACP command in T3 Settings → Providers → Add provider → Show more. Choose Relay.exe with the one argument `acp`. Remove the existing Relay registration first if moving the executable.

To disable Relay, uncheck every model and save. To remove it, delete its provider in T3, close the app and delete the vault and app files.

## What runs

The GUI requests catalogs when it opens, when keys change and on refresh. A separate headless instance handles newline-delimited JSON-RPC on stdin/stdout when launched by T3. It exits on EOF. T3 controls the lifetime of the connection and can probe providers or keep sessions open. Text history and per-key cooldowns are held in memory for that process. There is no conversation resume, streaming display, attachment support or MCP client.

Requests go directly to the selected provider. On authentication failures, rate limits, temporary server errors or connection failures, Relay retries the same request with the next key in order. It honors numeric Retry-After up to one day, otherwise waiting 30 seconds before reusing a failed key. Shared account/project limits may affect every key. Timeouts can cause duplicate provider-side processing. Ordinary request errors stop immediately.

The model can request PowerShell commands. Relay sends each command to the ACP client for permission. Review the full command and use T3's approval mode. If T3 grants permissions automatically, commands can run with your Windows privileges. Commands are not sandboxed and returned output goes to your selected provider. DPAPI protects stored data from other accounts, not programs running as you.

## Model policy

By default, live model IDs are intersected with the conservative list in src/providers.rs. Turn off **Free-tier models only** to see the full catalog for a provider. Turning the filter back on removes paid or unverified models from the selection. Save to apply the selection in T3 Code. New models need a reviewed allowlist update. Eligibility does not establish account pricing, remaining quota or regional availability. Use only free-tier projects without paid billing. No prompt is needed to fetch the catalog.

- [Google](https://ai.google.dev/gemini-api/docs/pricing) includes Gemini Helium and Hydrogen when returned.
- [TokenRouter](https://www.tokenrouter.com/models/deepseek/deepseek-v4.1-flash-1214-free/) permits only deepseek/deepseek-v4.1-flash-1214-free.
- [Direct DeepSeek](https://api-docs.deepseek.com/quick_start/pricing/) has no verified free inference model in this release. Its keys and discovery remain separate.

## Development

Install stable Rust, Visual Studio Build Tools with the **Desktop development with C++** workload, and a Windows SDK. Run the following in an **x64 Native Tools Command Prompt** from the repository root.

```powershell
rustup target add x86_64-pc-windows-msvc --toolchain stable
cargo +stable test --locked --release --target x86_64-pc-windows-msvc
cargo +stable build --locked --release --target x86_64-pc-windows-msvc
powershell -NoProfile -ExecutionPolicy Bypass -File smoke.ps1 -Executable target\x86_64-pc-windows-msvc\release\relay.exe
```

The MSVC build links the WebView2 loader statically. The smoke test uses a temporary encrypted vault with dummy keys and exercises the ACP executable offline.

The local GNU build uses `cargo-gnu.ps1`, the stable GNU Rust toolchain, and LLVM-MinGW in the directory configured by the script. It also requires the x64 `WebView2Loader.dll` from the WebView2 SDK in `assets/` at build time. The GNU build embeds the DLL and extracts it to the Relay folder under `%LOCALAPPDATA%` when the GUI opens.

## Releases

GitHub Actions builds and tests the Windows x64 MSVC executable on pushes to `main` and on pull requests. Pushing a version tag such as `v1.0` also publishes the tested Windows ZIP to GitHub Releases.

## License

Relay source code is available under the [MIT License](LICENSE). Third-party components retain their own licenses.
