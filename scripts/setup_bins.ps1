#Requires -Version 5.1
<#
.SYNOPSIS
    Verifica o descarga los binarios externos de vidrestore-rs en bin/.

.DESCRIPTION
    Sin parametros solo verifica. Con -Download descarga lo que falte.
    Devuelve 0 si estan ffmpeg y ffprobe; 1 si falta alguno o si falla
    una descarga.

.EXAMPLE
    .\scripts\setup_bins.ps1

.EXAMPLE
    .\scripts\setup_bins.ps1 -Download

.EXAMPLE
    .\scripts\setup_bins.ps1 -Download -Only ffmpeg,realesrgan -Force
#>
[CmdletBinding()]
param(
    [switch]$Download,

    [ValidateSet('ffmpeg', 'realesrgan', 'rife')]
    [string[]]$Only,

    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# Sin barra de progreso, Invoke-WebRequest es mucho mas rapido en 5.1.
$ProgressPreference = 'SilentlyContinue'

if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
}

$rootDir = [IO.Path]::GetDirectoryName($PSScriptRoot)
$binDir = [IO.Path]::Combine($rootDir, 'bin')

$packages = [ordered]@{
    ffmpeg     = @{
        Url      = 'https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip'
        SizeText = 'unos 119 MB'
        # Cambia con cada version: el hash vigente se consulta al descargar.
        Size     = $null
        Sha256   = $null
        Manual   = "copia bin\ffmpeg.exe y bin\ffprobe.exe del zip en $binDir"
    }
    # El zip del repositorio Real-ESRGAN-ncnn-vulkan NO sirve: no incluye
    # los modelos. Hay que usar el publicado en el repositorio Real-ESRGAN.
    realesrgan = @{
        Url      = 'https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesrgan-ncnn-vulkan-20220424-windows.zip'
        SizeText = '45474481 bytes, unos 43 MiB'
        Size     = 45474481
        Sha256   = 'abc02804e17982a3be33675e4d471e91ea374e65b70167abc09e31acb412802d'
        Manual   = "copia realesrgan-ncnn-vulkan.exe, vcomp140.dll y models\ en $([IO.Path]::Combine($binDir, 'realesrgan-ncnn-vulkan'))"
    }
    rife       = @{
        Url      = 'https://github.com/nihui/rife-ncnn-vulkan/releases/download/20221029/rife-ncnn-vulkan-20221029-windows.zip'
        SizeText = '431540241 bytes, unos 412 MiB'
        Size     = 431540241
        # El proyecto no publica hash: solo se comprueba el tamano.
        Sha256   = $null
        Manual   = "copia rife-ncnn-vulkan.exe, vcomp140.dll y rife-v4.6\ en $([IO.Path]::Combine($binDir, 'rife-ncnn-vulkan'))"
    }
}

# Companions: lo que debe acompanar al ejecutable cuando esta dentro de bin/.
$tools = @(
    @{ Name = 'ffmpeg'; Package = 'ffmpeg'; Required = $true; Companions = @() }
    @{ Name = 'ffprobe'; Package = 'ffmpeg'; Required = $true; Companions = @() }
    @{ Name = 'realesrgan-ncnn-vulkan'; Package = 'realesrgan'; Required = $false
       Companions = @('vcomp140.dll', 'models') }
    @{ Name = 'rife-ncnn-vulkan'; Package = 'rife'; Required = $false
       Companions = @('vcomp140.dll', 'rife-v4.6') }
)

function Test-Companions {
    param([string]$Directory, [object[]]$Companions)

    foreach ($companion in $Companions) {
        $path = [IO.Path]::Combine($Directory, $companion)
        if ([IO.File]::Exists($path)) { continue }
        if ([IO.Directory]::Exists($path) -and @([IO.Directory]::GetFiles($path)).Count -gt 0) { continue }
        return $false
    }
    return $true
}

# Mismo orden que el programa: bin/, bin/<nombre>/ y el PATH.
function Find-Tool {
    param([hashtable]$Tool)

    $file = "$($Tool.Name).exe"
    $inBin = @(
        [IO.Path]::Combine($binDir, $file),
        [IO.Path]::Combine($binDir, $Tool.Name, $file)
    )
    foreach ($candidate in $inBin) {
        if ([IO.File]::Exists($candidate) -and
            (Test-Companions ([IO.Path]::GetDirectoryName($candidate)) $Tool.Companions)) {
            return $candidate
        }
    }

    foreach ($entry in ([string]$env:PATH).Split([IO.Path]::PathSeparator)) {
        $directory = $entry.Trim().Trim('"')
        if (-not $directory) { continue }
        try {
            $candidate = [IO.Path]::Combine($directory, $file)
        }
        catch {
            # Entrada del PATH con caracteres no validos.
            continue
        }
        if ([IO.File]::Exists($candidate)) { return $candidate }
    }
    return $null
}

function Remove-IfExists {
    param([string]$Path)

    if (Test-Path -LiteralPath $Path) {
        Remove-Item -LiteralPath $Path -Recurse -Force
    }
}

# Instala cada origen (archivo o carpeta) en su destino. Si algo falla,
# los destinos anteriores se restauran.
function Install-Items {
    param([Collections.Specialized.OrderedDictionary]$Items)

    try {
        # Primero se copia todo al mismo disco que el destino.
        foreach ($target in $Items.Keys) {
            Remove-IfExists "$target.nuevo"
            Remove-IfExists "$target.anterior"
            Copy-Item -LiteralPath $Items[$target] -Destination "$target.nuevo" -Recurse
        }
        try {
            foreach ($target in $Items.Keys) {
                if (Test-Path -LiteralPath $target) {
                    Move-Item -LiteralPath $target -Destination "$target.anterior"
                }
                Move-Item -LiteralPath "$target.nuevo" -Destination $target
            }
        }
        catch {
            foreach ($target in $Items.Keys) {
                if (Test-Path -LiteralPath "$target.anterior") {
                    Remove-IfExists $target
                    Move-Item -LiteralPath "$target.anterior" -Destination $target
                }
            }
            throw
        }
    }
    finally {
        foreach ($target in $Items.Keys) {
            Remove-IfExists "$target.nuevo"
        }
    }

    foreach ($target in $Items.Keys) {
        try {
            Remove-IfExists "$target.anterior"
        }
        catch {
            Write-Warning "No se pudo borrar $target.anterior; borralo a mano."
        }
    }
}

function Save-Url {
    param([string]$Url, [string]$SizeText, [string]$OutFile)

    Write-Host "Descargando $Url ($SizeText)..."
    Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing
}

# Comprueba el zip antes de extraerlo; si no coincide, lo borra y falla.
function Test-Package {
    param([string]$Zip, $Size, [string]$Sha256)

    $length = (Get-Item -LiteralPath $Zip).Length
    if ($null -ne $Size -and $length -ne $Size) {
        Remove-Item -LiteralPath $Zip -Force
        throw "Tamano incorrecto: $length bytes, se esperaban $Size."
    }

    $hash = (Get-FileHash -LiteralPath $Zip -Algorithm SHA256).Hash.ToLowerInvariant()
    if (-not $Sha256) {
        Write-Host "SHA-256 calculado (sin hash publicado con que comparar): $hash"
    }
    elseif ($hash -ne $Sha256) {
        Remove-Item -LiteralPath $Zip -Force
        throw "SHA-256 incorrecto: $hash, se esperaba $Sha256."
    }
    else {
        Write-Host 'SHA-256 correcto.'
    }
}

function Assert-Exists {
    param([string]$Path)

    if (-not (Test-Path -LiteralPath $Path)) {
        throw "El zip no tiene el contenido esperado: falta $([IO.Path]::GetFileName($Path))."
    }
}

function Install-Package {
    param([string]$Key)

    $package = $packages[$Key]
    $tempDir = [IO.Path]::Combine([IO.Path]::GetTempPath(), 'vidrestore-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($tempDir)

    try {
        $sha256 = $package.Sha256
        if ($Key -eq 'ffmpeg') {
            $hashFile = [IO.Path]::Combine($tempDir, 'ffmpeg.sha256')
            Save-Url "$($package.Url).sha256" 'menos de 1 KB' $hashFile
            $sha256 = ([string](Get-Content -LiteralPath $hashFile -Raw)).Trim().ToLowerInvariant()
            if ($sha256 -notmatch '^[0-9a-f]{64}$') {
                throw 'El archivo .sha256 descargado no contiene un hash valido.'
            }
        }

        $zip = [IO.Path]::Combine($tempDir, "$Key.zip")
        Save-Url $package.Url $package.SizeText $zip
        Test-Package $zip $package.Size $sha256

        Write-Host 'Extrayendo...'
        $extractDir = [IO.Path]::Combine($tempDir, 'extraido')
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [IO.Compression.ZipFile]::ExtractToDirectory($zip, $extractDir)

        $items = [ordered]@{}
        if ($Key -eq 'ffmpeg') {
            $folders = @(Get-ChildItem -LiteralPath $extractDir -Directory)
            if ($folders.Count -ne 1) {
                throw 'El zip no tiene el contenido esperado: no hay una unica carpeta raiz.'
            }
            foreach ($file in 'ffmpeg.exe', 'ffprobe.exe') {
                $source = [IO.Path]::Combine($folders[0].FullName, 'bin', $file)
                Assert-Exists $source
                $items[[IO.Path]::Combine($binDir, $file)] = $source
            }
        }
        else {
            if ($Key -eq 'realesrgan') {
                $name = 'realesrgan-ncnn-vulkan'
                $sourceDir = $extractDir
                $models = 'models'
            }
            else {
                $name = 'rife-ncnn-vulkan'
                $sourceDir = [IO.Path]::Combine($extractDir, 'rife-ncnn-vulkan-20221029-windows')
                $models = 'rife-v4.6'
            }

            # Solo se instala lo necesario.
            $stageDir = [IO.Path]::Combine($tempDir, $name)
            [void][IO.Directory]::CreateDirectory($stageDir)
            foreach ($item in "$name.exe", 'vcomp140.dll', $models) {
                $source = [IO.Path]::Combine($sourceDir, $item)
                Assert-Exists $source
                Copy-Item -LiteralPath $source -Destination ([IO.Path]::Combine($stageDir, $item)) -Recurse
            }
            $items[[IO.Path]::Combine($binDir, $name)] = $stageDir
        }

        [void][IO.Directory]::CreateDirectory($binDir)
        Install-Items $items
        Write-Host "Instalado en $binDir" -ForegroundColor Green
    }
    finally {
        try {
            Remove-IfExists $tempDir
        }
        catch {
            Write-Warning "No se pudo borrar la carpeta temporal $tempDir"
        }
    }
}

$selected = @(if ($Only) { $Only } else { $packages.Keys })
$failed = @()

if ($Download) {
    foreach ($key in $packages.Keys) {
        if ($selected -notcontains $key) { continue }

        $missing = @($tools | Where-Object { $_.Package -eq $key -and -not (Find-Tool $_) })
        if (-not $Force -and $missing.Count -eq 0) {
            Write-Host "${key}: ya esta disponible, no se descarga."
            continue
        }

        try {
            Install-Package $key
        }
        catch {
            Write-Host "ERROR al instalar ${key}: $($_.Exception.Message)" -ForegroundColor Red
            $failed += $key
        }
    }
    Write-Host ''
}
elseif ($Force) {
    Write-Warning '-Force solo tiene efecto junto con -Download.'
}

$requiredMissing = $false
$optionalMissing = $false
$pending = @()

foreach ($tool in $tools) {
    $path = Find-Tool $tool
    if (-not $path) {
        if ($tool.Required) { $requiredMissing = $true }
    }
    if ($selected -notcontains $tool.Package) { continue }

    if ($path) {
        Write-Host "OK     $($tool.Name): $path" -ForegroundColor Green
        continue
    }

    Write-Host "FALTA  $($tool.Name)" -ForegroundColor Yellow
    if (-not $tool.Required) { $optionalMissing = $true }
    if ($pending -notcontains $tool.Package) { $pending += $tool.Package }
}

if ($pending.Count -gt 0) {
    Write-Host ''
    Write-Host 'Para descargar lo que falta:'
    Write-Host '  .\scripts\setup_bins.ps1 -Download'
    Write-Host 'O a mano:'
    foreach ($key in $pending) {
        Write-Host "  ${key}: $($packages[$key].Url)"
        Write-Host "    $($packages[$key].Manual)"
    }
}

if ($optionalMissing) {
    Write-Host ''
    Write-Host 'Las herramientas de IA son opcionales: sin Real-ESRGAN se escala con Lanczos y sin RIFE se conservan los FPS.'
}

if ($requiredMissing) {
    Write-Host ''
    Write-Host 'Faltan ffmpeg o ffprobe, que son obligatorios.' -ForegroundColor Red
}

if ($requiredMissing -or $failed.Count -gt 0) { exit 1 }
exit 0
