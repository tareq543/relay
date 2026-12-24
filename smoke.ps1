# Run in a separate PowerShell process. No network requests or actual T3 settings.
param([string]$Executable = (Join-Path $PSScriptRoot "Relay.exe"))

$ErrorActionPreference = 'Stop'
$Executable = (Resolve-Path -LiteralPath $Executable).ProviderPath
Add-Type -AssemblyName System.Security
$env:LOCALAPPDATA=Join-Path $PSScriptRoot "target\test-$PID"
$vault=New-Item -ItemType Directory -Force -Path "$env:LOCALAPPDATA\Relay"
$config='{"Google":{"keys":["fake"],"models":["gemini-helium"]},"TokenRouter":{"keys":["fake"],"models":["deepseek/deepseek-v4.1-flash-1214-free"]}}'
$blob=[Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($config),$null,'CurrentUser')
[IO.File]::WriteAllBytes("$vault\vault.bin",$blob)
$agent=New-Object System.Diagnostics.Process
$agent.StartInfo.FileName=$Executable
$agent.StartInfo.Arguments="acp"
$agent.StartInfo.UseShellExecute=$false
$agent.StartInfo.RedirectStandardInput=$true
$agent.StartInfo.RedirectStandardOutput=$true
$null=$agent.Start()
function Invoke-RelayTest($method,$params){
 $agent.StandardInput.WriteLine((@{jsonrpc='2.0';id=3;method=$method;params=$params}|ConvertTo-Json -Compress -Depth 6))
 $read=$agent.StandardOutput.ReadLineAsync()
 if(!$read.Wait(5000) -or !$read.Result){throw "Missing response for $method"}
 return ($read.Result | ConvertFrom-Json)
}
try {
 $hello=Invoke-RelayTest 'initialize' @{protocolVersion=1;clientCapabilities=@{}}
 if($hello.result.protocolVersion -ne 1){throw "Handshake failed"}
 $session=(Invoke-RelayTest 'session/new' @{cwd=$PSScriptRoot;mcpServers=@()}).result
 if($session.models.availableModels.Count -ne 2){throw "Expected two models"}
 $selected=Invoke-RelayTest 'session/set_config_option' @{sessionId=$session.sessionId;configId='model';value='TokenRouter/deepseek/deepseek-v4.1-flash-1214-free'}
 if($selected.result.configOptions[0].currentValue -ne 'TokenRouter/deepseek/deepseek-v4.1-flash-1214-free'){throw "Selection failed"}
 $bad=Invoke-RelayTest 'session/set_model' @{sessionId=$session.sessionId;modelId='Google/unselected'}
 if(!$bad.error){throw "Unselected model accepted"}
 $agent.StandardInput.Close()
 if(!$agent.WaitForExit(5000) -or $agent.ExitCode -ne 0){throw "Shutdown failed"}
 'ACP handshake, model discovery, selection, rejection and shutdown passed'
} finally {
 if(!$agent.HasExited){$agent.Kill()}
 Remove-Item -LiteralPath "$vault\vault.bin"
}
