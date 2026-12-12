param([Parameter(Mandatory=$true)][string]$Name, [Parameter(Mandatory=$true)][string]$Command)
Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$env:RUSTUP_HOME='E:\hajimi-tools\rustup'
$env:CARGO_HOME='E:\hajimi-tools\cargo'
$env:PATH='E:\hajimi-tools\cargo\bin;'+$env:PATH
$ErrorActionPreference='Continue'
$root='docs/handoffs/evidence/S1-06'
$start=Get-Date -Format o
$global:LASTEXITCODE=0
$output = & cmd.exe /d /c "$Command 2>&1"
$code=$LASTEXITCODE
@("START=$start", "CWD=$((Get-Location).Path)", 'RUSTUP_HOME=E:\hajimi-tools\rustup', 'CARGO_HOME=E:\hajimi-tools\cargo', 'PATH_PREFIX=E:\hajimi-tools\cargo\bin', "COMMAND=$Command", $output, "EXIT_CODE=$code", "END=$(Get-Date -Format o)") | Out-File -Encoding utf8 "$root/$Name.txt"
$output | Write-Output
Write-Output "EXIT_CODE=$code"
exit $code
