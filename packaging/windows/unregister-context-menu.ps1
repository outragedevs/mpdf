<#
.SYNOPSIS
  Remove portable mPDF Windows Explorer right-click context menu entries.

.DESCRIPTION
  Removes only the portable mPDF.Portable.* context menu registry keys created by
  register-context-menu.ps1 and prunes parent keys only when empty. Never touches
  MSI-installed PdfCraft.* entries, default app associations or other programs.

  By default removes entries from the current user (HKCU:\Software\Classes).
  Use -AllUsers in an elevated PowerShell to remove machine-wide entries
  (HKLM:\Software\Classes).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\unregister-context-menu.ps1
  powershell -ExecutionPolicy Bypass -File .\unregister-context-menu.ps1 -AllUsers
#>
param(
  [switch] $AllUsers
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($AllUsers) {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = New-Object Security.Principal.WindowsPrincipal($identity)
  if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw '-AllUsers requires an elevated PowerShell (Run as Administrator).'
  }
}

$Root = if ($AllUsers) { [Microsoft.Win32.Registry]::LocalMachine } else { [Microsoft.Win32.Registry]::CurrentUser }
$ScopeLabel = if ($AllUsers) { 'HKLM (all users)' } else { 'HKCU (current user)' }

function Remove-SubKeyIfPresent([string] $SubKey) {
  $idx = $SubKey.LastIndexOf('\')
  if ($idx -lt 1) { return }
  $parentPath = $SubKey.Substring(0, $idx)
  $childName = $SubKey.Substring($idx + 1)
  # Use the .NET Registry API directly so '*' in Software\Classes\*\shell is never treated as a wildcard.
  $parent = $Root.OpenSubKey($parentPath, $true)
  if ($null -ne $parent) {
    try {
      $parent.DeleteSubKeyTree($childName, $false)
    } finally {
      $parent.Dispose()
    }
  }
}

function Remove-IfEmpty([string] $SubKey) {
  $key = $Root.OpenSubKey($SubKey, $false)
  if ($null -eq $key) { return }
  $isEmpty = $false
  try {
    $isEmpty = ($key.ValueCount -eq 0 -and $key.SubKeyCount -eq 0)
  } finally {
    $key.Dispose()
  }
  if ($isEmpty) {
    $idx = $SubKey.LastIndexOf('\')
    if ($idx -lt 1) { return }
    $parentPath = $SubKey.Substring(0, $idx)
    $childName = $SubKey.Substring($idx + 1)
    $parent = $Root.OpenSubKey($parentPath, $true)
    if ($null -ne $parent) {
      try {
        $parent.DeleteSubKey($childName, $false)
      } finally {
        $parent.Dispose()
      }
    }
  }
}

function Notify-ShellChange {
  try {
    if (-not ('MpdfShellNotify' -as [type])) {
      Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MpdfShellNotify {
    [DllImport("shell32.dll", CharSet = CharSet.Auto, SetLastError = true)]
    public static extern void SHChangeNotify(uint wEventId, uint uFlags, IntPtr dwItem1, IntPtr dwItem2);
}
'@
    }
    [MpdfShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)
  } catch {
    # PowerShell Constrained Language Mode blocks Add-Type; registry keys are already removed.
    Write-Warning "Could not notify Windows Explorer immediately ($($_.Exception.Message)). Registry entries were removed; sign out and back in or restart Explorer if the menu does not refresh at once."
  }
}

foreach ($verb in @('mPDF.Portable.Edit', 'mPDF.Portable.Print', 'mPDF.Portable.SaveFixed')) {
  Remove-SubKeyIfPresent "Software\Classes\SystemFileAssociations\.pdf\shell\$verb"
}
Remove-SubKeyIfPresent 'Software\Classes\*\shell\mPDF.Portable.Combine'

$convertExts = @('.png', '.jpg', '.jpeg', '.tif', '.tiff', '.bmp', '.txt')
foreach ($ext in $convertExts) {
  Remove-SubKeyIfPresent "Software\Classes\SystemFileAssociations\$ext\shell\mPDF.Portable.CreatePdf"
}

foreach ($ext in (@('.pdf') + $convertExts)) {
  Remove-IfEmpty "Software\Classes\SystemFileAssociations\$ext\shell"
  Remove-IfEmpty "Software\Classes\SystemFileAssociations\$ext"
}
Remove-IfEmpty 'Software\Classes\SystemFileAssociations'
Remove-IfEmpty 'Software\Classes\*\shell'

Notify-ShellChange
Write-Output "Removed portable mPDF Explorer context menu entries from $ScopeLabel."
