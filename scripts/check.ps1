# Run from any directory. Use -Stress to include the concurrent HTTP queue test.
[CmdletBinding()]
param(
    [switch]$Stress,
    [ValidateRange(1, 100)]
    [int]$Repeat = 1
)

$ErrorActionPreference = 'Stop'
function Invoke-NavoCheck {
    param([string]$Program, [string[]]$Arguments)

    Write-Host "> $Program $($Arguments -join ' ')"
    & $Program @Arguments
    # Windows PowerShell does not turn nonzero native exit codes into exceptions.
    if ($LASTEXITCODE -ne 0) {
        throw "$Program exited with code $LASTEXITCODE"
    }
}

Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
try {
    # Use the same artifacts as the desktop launcher even if another project
    # sets a global CARGO_TARGET_DIR.
    $build = @('--locked', '--target-dir', 'target')
    Invoke-NavoCheck cargo @('fmt', '--package', 'navo', '--', '--check')
    Invoke-NavoCheck npm.cmd @('exec', '--yes', '--package=prettier@3.6.2', '--',
        'prettier', '--check', 'web/*.{js,css,html}', 'tests/*.cjs')
    Invoke-NavoCheck cargo (@('clippy') + $build + @('--features', 'pilot', '--all-targets', '--no-deps', '--', '-D', 'warnings'))

    for ($run = 1; $run -le $Repeat; $run++) {
        Write-Host "Test pass $run of $Repeat"
        Invoke-NavoCheck node @('--test', 'tests/threads.test.cjs', 'tests/checks.test.cjs', 'tests/pilot.test.cjs', 'tests/review.test.cjs', 'tests/ui.test.cjs')
        Invoke-NavoCheck cargo (@('test') + $build)
        if ($Stress) {
            Invoke-NavoCheck cargo (@('test') + $build + @('--test', 'desktop',
                'concurrent_replies_form_one_persistent_chain', '--', '--ignored', '--exact'))
        }
    }
} finally {
    Pop-Location
}
