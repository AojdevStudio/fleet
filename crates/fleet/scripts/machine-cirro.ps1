# Read-only: which Cirro records UI proof here. One row: `ok <version>`, `missing`, `timeout`
# or `failed <exit code> <output>`. `cirro --version` is stopped after 5 seconds.
function CirroRow($value) {
  $text = ([string]$value -replace '[\t\r\n]+', ' ')
  if ($text.Length -gt 300) { $text = $text.Substring(0, 300) }
  Write-Output "RFM`tcirro`t$text"
}
try {
  $cirro = Get-Command cirro -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($null -eq $cirro) {
    CirroRow 'missing'
  } else {
    $start = [Diagnostics.ProcessStartInfo]::new($cirro.Source, '--version')
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($start)
    $out = $process.StandardOutput.ReadToEndAsync()
    $err = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(5000)) {
      $process.Kill()
      CirroRow 'timeout'
    } elseif ($process.ExitCode -eq 0) {
      CirroRow "ok $($out.Result)"
    } else {
      CirroRow "failed $($process.ExitCode) $($out.Result) $($err.Result)"
    }
  }
} catch {
  CirroRow "failed 1 $($_.Exception.Message)"
}
