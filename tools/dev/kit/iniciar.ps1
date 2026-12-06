# Start script of the portable kit (tools/dev/kit.ps1 copies it into the kit, saved as UTF-8 with BOM so Windows
# PowerShell reads its accents). It checks WebView2 and Docker, starts ONLY the local proof server (bound to
# 127.0.0.1:6300, never to the network: it receives the witnesses) and opens the app. It never starts anything that
# spends: there is no payer in the kit. User-facing text in Spanish, formal.
#
#   Double click "Iniciar NightMail.cmd", or: powershell -ExecutionPolicy Bypass -File iniciar.ps1
$ErrorActionPreference = 'Continue'

$Kit = $PSScriptRoot
$App = Join-Path $Kit 'NightMail.exe'
$Node = Join-Path $Kit 'node\node.exe'
# The proof server already used by NightMail, pinned by digest (the same image as infra/devnet and infra/preprod).
$ProverImage = 'midnightntwrk/proof-server:9.0.2@sha256:787ef99db4b4706eb14d94ad389ca45f1c09bcdf740afecb01899bfbda63dc64'
$ProverName = 'nightmail-proof-server'
$ProverUrl = 'http://127.0.0.1:6300/version'
# The proof server of the preprod server (infra/preprod/docker-compose.yml), present only on the PC that hosts it.
$ServerProverName = 'nightmail-preprod-proof-server'

function Say([string]$text) { Write-Host $text }
function Stop-With([string]$text) {
    Write-Host ''
    Write-Host $text -ForegroundColor Yellow
    Write-Host ''
    Read-Host 'Pulse Intro para cerrar esta ventana' | Out-Null
    exit 1
}

Say 'NightMail. Preparando el inicio.'

# 1. The kit is complete.
foreach ($f in @($App, $Node, (Join-Path $Kit 'sidecar\index.mjs'))) {
    if (-not (Test-Path -LiteralPath $f -PathType Leaf)) {
        Stop-With "Falta el archivo $f. Descomprima de nuevo la carpeta completa de NightMail y vuelva a intentarlo."
    }
}
# Files copied from a download carry a mark that makes Windows ask before running them.
Unblock-File -LiteralPath $App, $Node -ErrorAction SilentlyContinue

# 2. WebView2 (Evergreen runtime), per machine or per user.
$wv2Id = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
$wv2 = @("HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$wv2Id", "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$wv2Id", "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$wv2Id") |
    ForEach-Object { (Get-ItemProperty $_ -Name pv -ErrorAction SilentlyContinue).pv } | Where-Object { $_ -and $_ -ne '0.0.0.0' } | Select-Object -First 1
if (-not $wv2) {
    Stop-With ('Falta Microsoft Edge WebView2, que NightMail necesita para mostrar su ventana. ' +
        'Instálelo desde developer.microsoft.com/microsoft-edge/webview2 (versión Evergreen) y vuelva a abrir NightMail.')
}
Say 'WebView2 instalado.'

# 3. Docker Desktop, for the proof server.
function Test-ProverUp {
    try {
        $r = Invoke-WebRequest -Uri $ProverUrl -UseBasicParsing -TimeoutSec 3
        return $r.StatusCode -eq 200
    } catch {
        return $false
    }
}

if (Test-ProverUp) {
    Say 'El generador de pruebas ya está en marcha en este equipo.'
} else {
    $desktopExe = @((Join-Path $env:ProgramFiles 'Docker\Docker\Docker Desktop.exe'), (Join-Path $env:LOCALAPPDATA 'Programs\Docker\Docker\Docker Desktop.exe')) |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    # Right after installing Docker Desktop, docker.exe may not be on PATH yet: it ships in resources\bin.
    if (-not (Get-Command docker.exe -ErrorAction SilentlyContinue) -and $desktopExe) {
        $bin = Join-Path (Split-Path $desktopExe) 'resources\bin'
        if (Test-Path -LiteralPath (Join-Path $bin 'docker.exe')) { $env:PATH = "$bin;$env:PATH" }
    }
    if (-not (Get-Command docker.exe -ErrorAction SilentlyContinue)) {
        Stop-With ('Falta Docker Desktop, que NightMail usa para generar en este equipo las pruebas de sus operaciones. ' +
            'Instálelo desde www.docker.com/products/docker-desktop, ábralo una vez y vuelva a abrir NightMail.')
    }

    function Test-DockerUp {
        & docker.exe info --format '{{.ServerVersion}}' *> $null
        return $LASTEXITCODE -eq 0
    }
    if (-not (Test-DockerUp)) {
        if (-not $desktopExe) {
            Stop-With 'Docker no responde. Abra Docker Desktop, espere a que indique que está en marcha y vuelva a abrir NightMail.'
        }
        Say 'Abriendo Docker Desktop. Puede tardar un par de minutos.'
        Start-Process -FilePath $desktopExe | Out-Null
        $until = (Get-Date).AddMinutes(4)
        while (-not (Test-DockerUp)) {
            if ((Get-Date) -gt $until) {
                Stop-With 'Docker Desktop no terminó de arrancar. Espere a que indique que está en marcha y vuelva a abrir NightMail.'
            }
            Start-Sleep -Seconds 3
        }
    }
    Say 'Docker en marcha.'

    # On the PC that hosts the preprod server (infra/preprod), the app uses that server's own proof server, published
    # on 127.0.0.1:6300. A second one would compete with the payer for memory, and ours (restart unless-stopped) would
    # take port 6300 and keep the server's from starting. So it is never created there: the server's is started by hand.
    $serverProver = (& docker.exe ps -a --filter "name=^$ServerProverName$" --format '{{.Names}}' 2>$null | Out-String).Trim()
    if ($serverProver) {
        Stop-With ('Este equipo aloja el servidor de NightMail, y NightMail usa aquí el generador de pruebas de ese servidor, que ahora ' +
            'no está en marcha. Basta con iniciar solo ese componente. En la carpeta del servidor (normalmente C:\nightmail-preprod) ejecute ' +
            '  docker compose up -d proof-server  y vuelva a abrir NightMail.')
    }

    # 4. The proof server, only on 127.0.0.1. A container of ours with another image or address is made again (its
    # downloaded parameters stay in the nightmail-zk-params volume).
    $existing = (& docker.exe ps -a --filter "name=^$ProverName$" --format '{{.Names}}' 2>$null | Out-String).Trim()
    if ($existing) {
        $image = (& docker.exe inspect $ProverName --format '{{.Config.Image}}' | Out-String).Trim()
        $hosts = (& docker.exe inspect $ProverName --format '{{range $p, $b := .HostConfig.PortBindings}}{{range $b}}{{.HostIp}}:{{.HostPort}} {{end}}{{end}}' | Out-String).Trim()
        if ($image -ne $ProverImage -or $hosts -ne '127.0.0.1:6300') {
            & docker.exe rm -f $ProverName *> $null
            $existing = ''
        }
    }
    if ($existing) {
        Say 'Iniciando el generador de pruebas.'
        & docker.exe start $ProverName *> $null
        if ($LASTEXITCODE -ne 0) { Stop-With 'No se pudo iniciar el generador de pruebas en Docker. Compruebe que Docker Desktop está en marcha y vuelva a intentarlo.' }
    } else {
        Say 'Preparando el generador de pruebas. La primera vez descarga unos 130 MB y puede tardar unos minutos.'
        & docker.exe run -d --name $ProverName --restart unless-stopped -p 127.0.0.1:6300:6300 `
            -v nightmail-zk-params:/var/cache/midnight/zk-params $ProverImage midnight-proof-server -v
        if ($LASTEXITCODE -ne 0) {
            Stop-With ('No se pudo preparar el generador de pruebas en Docker. Compruebe la conexión a internet y que el puerto 6300 ' +
                'no lo usa otro programa, y vuelva a intentarlo.')
        }
    }
    $until = (Get-Date).AddMinutes(2)
    while (-not (Test-ProverUp)) {
        if ((Get-Date) -gt $until) {
            Stop-With 'El generador de pruebas no responde. Vuelva a abrir NightMail dentro de un momento.'
        }
        Start-Sleep -Seconds 2
    }
    Say 'Generador de pruebas en marcha.'
}

# 5. The app. Never two windows from this kit.
$running = Get-Process -Name 'NightMail' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $App }
if ($running) {
    Say 'NightMail ya está abierto.'
    exit 0
}
$logs = Join-Path $Kit 'registros'
New-Item -ItemType Directory -Force $logs | Out-Null
try {
    # Hidden: the console of this build. The app's own window opens anyway.
    Start-Process -FilePath $App -WorkingDirectory $Kit -WindowStyle Hidden -ErrorAction Stop `
        -RedirectStandardOutput (Join-Path $logs 'nightmail.log') -RedirectStandardError (Join-Path $logs 'nightmail.err.log')
} catch {
    Stop-With 'No se pudo abrir NightMail. Compruebe que la carpeta está completa y que tiene permiso para escribir en ella.'
}
Say 'NightMail abierto. Puede cerrar esta ventana.'
Start-Sleep -Seconds 3
