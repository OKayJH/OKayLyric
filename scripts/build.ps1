param(
    [switch]$TestOnly,
    [switch]$Bundle,
    [switch]$DebugBuild
)

$ErrorActionPreference = "Continue"
$repoRoot = Split-Path -Parent $PSScriptRoot

# 自动补齐常见自定义 Rust 安装路径
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $fallbackCargo = "D:\Install\Rust\cargo\bin"
    if (Test-Path $fallbackCargo) {
        $env:RUSTUP_HOME = "D:\Install\Rust\rustup"
        $env:CARGO_HOME = "D:\Install\Rust\cargo"
        $env:Path = "$fallbackCargo;$env:Path"
    }
}

Push-Location $repoRoot
try {
    Write-Host "==> 运行核心模块单元测试..." -ForegroundColor Cyan
    cargo test -p audio-capture -p recognizer -p lyrics-provider -p sync-engine
    if ($LASTEXITCODE -ne 0) { throw "核心单元测试失败" }

    if ($TestOnly) {
        Write-Host "==> 单元测试全部通过。" -ForegroundColor Green
        return
    }

    Write-Host "==> 构建前端界面资源..." -ForegroundColor Cyan
    Push-Location (Join-Path $repoRoot "app")
    try {
        if (-not (Test-Path "node_modules")) {
            npm install
            if ($LASTEXITCODE -ne 0) { throw "前端依赖安装失败" }
        }
        npm run build
        if ($LASTEXITCODE -ne 0) { throw "前端构建失败" }
    } finally {
        Pop-Location
    }

    if ($Bundle) {
        Write-Host "==> 打包 Windows 安装程序..." -ForegroundColor Cyan
        Push-Location (Join-Path $repoRoot "app")
        try {
            npx tauri build
            if ($LASTEXITCODE -ne 0) { throw "Tauri 安装包构建失败" }
        } finally {
            Pop-Location
        }
        return
    }

    Write-Host "==> 编译 OKayLyric 桌面可执行文件..." -ForegroundColor Cyan
    if ($DebugBuild) {
        cargo build -p okaylyric-app --features custom-protocol
        if ($LASTEXITCODE -ne 0) { throw "Debug 编译失败" }
        Write-Host "==> 编译完成: target\debug\OKayLyric.exe" -ForegroundColor Green
    } else {
        cargo build --release -p okaylyric-app --features custom-protocol
        if ($LASTEXITCODE -ne 0) { throw "Release 编译失败" }
        Write-Host "==> 编译完成: target\release\OKayLyric.exe" -ForegroundColor Green
    }
} finally {
    Pop-Location
}