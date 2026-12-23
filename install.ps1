# Installs the latest stable AgentEnv release for Windows into %USERPROFILE%\.local\bin.
# Run it again to update.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $name = 'agent-env-windows-x64.exe'
    $source = 'https://github.com/agenticorghq/agent-env/releases/latest/download'
    if ($env:AGENT_ENV_INSTALL_SOURCE) { $source = $env:AGENT_ENV_INSTALL_SOURCE }
    $bin = Join-Path $env:USERPROFILE '.local\bin'
    $target = Join-Path $bin 'agent-env.exe'
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    $download = Join-Path $bin ('.agent-env-install-' + [guid]::NewGuid().ToString('N') + '.exe')
    try {
        Invoke-WebRequest -UseBasicParsing -Uri "$source/$name" -OutFile $download
        Invoke-WebRequest -UseBasicParsing -Uri "$source/$name.sha256" -OutFile "$download.sha256"
        $expected = ((Get-Content -Raw "$download.sha256").Trim() -split '\s+')[0]
        $actual = (Get-FileHash -Algorithm SHA256 $download).Hash
        if ($expected.Length -ne 64 -or $actual -ne $expected) { throw 'Release checksum mismatch' }
        $version = & $download version
        if ($LASTEXITCODE -ne 0) { throw 'The downloaded AgentEnv did not start' }
        Move-Item -Force $download $target
        Write-Host "Installed $target ($version)"
        if (($env:PATH -split ';') -notcontains $bin) {
            Write-Host "Add $bin to your PATH to run agent-env directly."
        }
    }
    finally {
        Remove-Item -Force -ErrorAction SilentlyContinue $download, "$download.sha256"
    }
}
