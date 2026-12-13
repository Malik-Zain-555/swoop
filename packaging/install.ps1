# Installs or updates Swoop on Windows, for the current user and without administrator rights.
#   irm https://github.com/Malik-Zain-555/swoop/releases/latest/download/install.ps1 | iex
# Remove it again in Settings, Apps, Installed apps.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue' # the progress bar makes downloads many times slower
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $from = if ($env:SWOOP_FROM) { $env:SWOOP_FROM } else { 'https://github.com/Malik-Zain-555/swoop/releases/latest/download' }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('swoop-' + [Guid]::NewGuid())
    New-Item -ItemType Directory $tmp | Out-Null
    try {
        Write-Host 'Downloading Swoop'
        $exe = Join-Path $tmp 'Swoop.exe'
        $sums = Join-Path $tmp 'SHA256SUMS.txt'
        Invoke-WebRequest "$from/Swoop.exe" -OutFile $exe -UseBasicParsing
        Invoke-WebRequest "$from/SHA256SUMS.txt" -OutFile $sums -UseBasicParsing
        $want = Get-Content $sums | Where-Object { $_ -match '^([0-9a-f]{64}) [ *]Swoop\.exe$' } | ForEach-Object { $Matches[1] }
        if (-not $want -or (Get-FileHash $exe -Algorithm SHA256).Hash -ne $want) { throw 'The download is damaged, please try again.' }
        $p = Start-Process $exe '--install' -Wait -PassThru
        if ($p.ExitCode -ne 0) { throw 'Swoop could not be installed.' }
        $app = Join-Path $env:LOCALAPPDATA 'Programs\Swoop\Swoop.exe'
        if (-not $env:SWOOP_QUIET) { Start-Process $app }
        Write-Host 'Swoop is installed. It is in your Start menu.'
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
}
