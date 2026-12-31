# Run in a separate PowerShell process. No network requests or actual T3 settings.
param([string]$Executable = (Join-Path $PSScriptRoot "Relay.exe"))

$ErrorActionPreference = 'Stop'
$Executable = (Resolve-Path -LiteralPath $Executable).ProviderPath
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Security
$env:LOCALAPPDATA=Join-Path $PSScriptRoot "target\test-$PID"
$vault=New-Item -ItemType Directory -Force -Path "$env:LOCALAPPDATA\Relay"
$models=@{
 Google='gemini-helium'
 TokenRouter='deepseek/deepseek-v4.1-flash-1214-free'
 Groq='openai/gpt-oss-20b'
 OpenRouter='openrouter/free'
 Kilo='google/gemma-4-31b-it:free'
 NVIDIA='nvidia/nemotron-3-ultra-550b-a55b'
 SambaNova='gpt-oss-120b'
 Cohere='command-a-03-2025'
 'Z.ai'='glm-4.7-flash'
 BigModel='glm-4.7-flash'
 Cloudflare='@cf/meta/llama-3.3-70b-instruct-fp8-fast'
 Ollama='qwen3:8b'
 OpenCode='opencode/deepseek-v4.1-flash-free'
 Antigravity='gemini-helium'
}
$pools=@{}
foreach($provider in $models.Keys){
 $pools[$provider]=@{keys=@('fake');models=@($models[$provider])}
}
$pools.Ollama.keys=@()
$pools.OpenCode.keys=@()
$pools.Antigravity.keys=@()
$pools.Cloudflare.keys=@('0123456789abcdef0123456789abcdef:fake')
$config=$pools | ConvertTo-Json -Depth 4 -Compress
$blob=[Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($config),$null,'CurrentUser')
[IO.File]::WriteAllBytes("$vault\vault.bin",$blob)
$workspace = Join-Path $env:LOCALAPPDATA 'workspace'
$external = Join-Path $workspace '.agents\skills\relay-smoke-skill'
$null = New-Item -ItemType Directory -Force -Path $external
[IO.File]::WriteAllText((Join-Path $external 'SKILL.md'), "---`nname: relay-smoke-skill`n---`nUse the smoke skill.")
$skillStore = @{
 skills = @(@{ name = 'concise'; description = 'Short replies'; instructions = 'Be concise.' })
 global = @{ default_skill = 'concise'; exempt_providers = @(); exempt_models = @() }
 providers = @{}
 models = @{}
}
function Save-TestSkills {
 [IO.File]::WriteAllText("$vault\skills.json", ($skillStore | ConvertTo-Json -Depth 6 -Compress), [Text.UTF8Encoding]::new($false))
}
function Start-RelayTest {
 $script:agent=New-Object System.Diagnostics.Process
 $agent.StartInfo.FileName=$Executable
 $agent.StartInfo.Arguments="acp"
 $agent.StartInfo.UseShellExecute=$false
 $agent.StartInfo.RedirectStandardInput=$true
 $agent.StartInfo.RedirectStandardOutput=$true
 $agent.StartInfo.RedirectStandardError=$true
 $null=$agent.Start()
 $script:stderr=$agent.StandardError.ReadToEndAsync()
}
function Stop-RelayTest {
 $agent.StandardInput.Close()
 if(!$agent.WaitForExit(5000) -or $agent.ExitCode -ne 0){throw "Shutdown failed"}
 $agent.Dispose()
 $script:agent=$null
}
$script:lastCommands=@()
function Invoke-RelayTest($method,$params){
 $agent.StandardInput.WriteLine((@{jsonrpc='2.0';id=3;method=$method;params=$params}|ConvertTo-Json -Compress -Depth 6))
 while($true){
  $read=$agent.StandardOutput.ReadLineAsync()
  if(!$read.Wait(10000) -or !$read.Result){
   if($agent.HasExited){
    throw "Missing response for $method. Relay exited with code $($agent.ExitCode). $($stderr.Result)"
   }
   throw "Timed out waiting for $method"
  }
  $msg=($read.Result | ConvertFrom-Json)
  if($msg.method -eq 'session/update'){
   if($msg.params.update.sessionUpdate -eq 'available_commands_update'){
    $script:lastCommands=@($msg.params.update.availableCommands | ForEach-Object { $_.name })
   }
   continue
  }
  return $msg
 }
}
try {
 Save-TestSkills
 Start-RelayTest
 $hello=Invoke-RelayTest 'initialize' @{protocolVersion=1;clientCapabilities=@{}}
 if($hello.result.protocolVersion -ne 1){throw "Handshake failed"}
 if(!$hello.result.agentInfo.version){throw "Agent version missing"}
 if($hello.result.agentCapabilities.promptCapabilities.image -ne $true){throw "Image prompts were not advertised"}
 if($null -eq $hello.result.agentCapabilities.sessionCapabilities.resume){throw "Session resume was not advertised"}
 $session=(Invoke-RelayTest 'session/new' @{cwd=$workspace;mcpServers=@()}).result
 if($session.models.availableModels.Count -ne $models.Count){throw "Missing models"}
 $initialEffort=$session.configOptions | Where-Object category -eq 'thought_level'
 if($initialEffort.id -ne 'reasoning_effort' -or $initialEffort.currentValue -ne 'default'){throw "Missing initial effort selector"}
 $groq=$session.models.availableModels | Where-Object modelId -eq "Groq/$($models.Groq)"
 if(($groq._meta.reasoningEfforts.value -join ',') -ne 'default,low,medium,high'){throw "Missing Groq effort metadata"}
 $cohere=$session.models.availableModels | Where-Object modelId -eq "Cohere/$($models.Cohere)"
 if($cohere._meta.supportsReasoningEffort -ne $false){throw "Missing unsupported effort metadata"}
 foreach($provider in $models.Keys){
  $id="$provider/$($models[$provider])"
  $selected=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value=$id}
  if($selected.result.configOptions[0].currentValue -ne $id){throw "Selection failed for $id"}
 }
 $null=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value="Google/$($models.Google)"}
 $high=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='reasoning_effort';value='xhigh'}
 if($high.result.configOptions[1].currentValue -ne 'xhigh'){throw "Effort selection failed"}
 $bad=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='reasoning_effort';value='max'}
 if(!$bad.error){throw "Unsupported effort accepted"}
 $switched=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value=$groq.modelId}
 if($switched.result.configOptions[1].currentValue -ne 'default'){throw "Effort carried over between models"}
 $switched=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value=$cohere.modelId}
 if($switched.result.configOptions.Count -ne 1){throw "Unexpected effort selector on Cohere"}
 $bad=Invoke-RelayTest 'session/set_model' @{sessionId=$session.sessionId;modelId='Google/unselected'}
 if(!$bad.error){throw "Unselected model accepted"}
 # Verify Antigravity advertises /usage-limit alongside custom skills, and non-Antigravity omits it.
 $null=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value="Antigravity/$($models.Antigravity)"}
 $null=Invoke-RelayTest 'session/set_model' @{sessionId=$session.sessionId;modelId='Google/unselected'}
 if($script:lastCommands -notcontains 'concise' -or $script:lastCommands -notcontains 'usage-limit'){throw "Missing Antigravity commands: $($script:lastCommands -join ',')"}
 $null=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value="Google/$($models.Google)"}
 $null=Invoke-RelayTest 'session/set_model' @{sessionId=$session.sessionId;modelId='Google/unselected'}
 if($script:lastCommands -notcontains 'concise' -or $script:lastCommands -notcontains 'relay-smoke-skill'){throw "Missing skills: $($script:lastCommands -join ',')"}
 if($script:lastCommands -contains 'usage-limit'){throw "Unexpected usage-limit on Google"}
 $closed=Invoke-RelayTest 'session/close' @{sessionId=$session.sessionId}
 if($closed.error){throw "Session close failed"}
 Stop-RelayTest

 $skillStore.disabled_external=@($external)
 Save-TestSkills
 Start-RelayTest
 $null=Invoke-RelayTest 'initialize' @{protocolVersion=1;clientCapabilities=@{}}
 $resumed=Invoke-RelayTest 'session/resume' @{sessionId=$session.sessionId;cwd=$workspace;mcpServers=@()}
 if($resumed.result.models.currentModelId -ne "Google/$($models.Google)"){throw "Session did not restore the selected model"}
 $script:lastCommands=@()
 $null=Invoke-RelayTest 'session/set_model' @{sessionId=$session.sessionId;modelId='Google/unselected'}
 if($script:lastCommands -notcontains 'concise' -or $script:lastCommands -contains 'relay-smoke-skill'){throw "Resumed session did not refresh skill toggles"}
 Stop-RelayTest

 [IO.File]::WriteAllText("$vault\vault.bin", 'invalid vault')
 Start-RelayTest
 $hello=Invoke-RelayTest 'initialize' @{protocolVersion=1;clientCapabilities=@{}}
 if($hello.result.protocolVersion -ne 1){throw "Could not initialize with an unreadable vault"}
 $failed=Invoke-RelayTest 'session/new' @{cwd=$workspace;mcpServers=@()}
 if($failed.error.message -notmatch 'Could not open the Relay vault'){throw "Missing vault error"}
 [IO.File]::WriteAllBytes("$vault\vault.bin",$blob)
 $recovered=Invoke-RelayTest 'session/resume' @{sessionId=$session.sessionId;cwd=$workspace;mcpServers=@()}
 if($recovered.result.models.currentModelId -ne "Google/$($models.Google)"){throw "Relay did not recover after fixing its configuration"}
 $pools.Google.disabled=$true
 $disabledConfig=$pools | ConvertTo-Json -Depth 4 -Compress
 $disabledBlob=[Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($disabledConfig),$null,'CurrentUser')
 [IO.File]::WriteAllBytes("$vault\vault.bin",$disabledBlob)
 $blocked=Invoke-RelayTest 'session/prompt' @{sessionId=$session.sessionId;prompt=@()}
 if($blocked.error.message -notmatch 'no longer enabled'){throw "An existing session still accepts prompts for a disabled provider"}
 $available=Invoke-RelayTest 'session/new' @{cwd=$workspace;mcpServers=@()}
 $otherSession=$available.result.sessionId
 if($available.result.models.availableModels.Count -ne ($models.Count - 1) -or
    $available.result.models.availableModels.modelId -contains "Google/$($models.Google)"){throw "Disabling Google changed the wrong models"}
 [IO.File]::WriteAllBytes("$vault\vault.bin",$blob)
 $restored=Invoke-RelayTest 'session/set_model' @{sessionId=$otherSession;modelId="Google/$($models.Google)"}
 if($restored.error){throw "Reactivating Google did not restore its model"}
 Stop-RelayTest
 'ACP handshake, model selection, skills, shutdown, session resume and configuration recovery passed'
} finally {
 if($agent -and !$agent.HasExited){$agent.Kill()}
 Remove-Item -LiteralPath "$vault\vault.bin" -ErrorAction SilentlyContinue
 Remove-Item -LiteralPath "$vault\skills.json" -ErrorAction SilentlyContinue
 if($otherSession){Remove-Item -LiteralPath "$vault\sessions\$otherSession.bin" -ErrorAction SilentlyContinue}
 if($session.sessionId){
  Remove-Item -LiteralPath "$vault\sessions\$($session.sessionId).bin" -ErrorAction SilentlyContinue
 }
 Remove-Item -LiteralPath "$external\SKILL.md" -ErrorAction SilentlyContinue
}
