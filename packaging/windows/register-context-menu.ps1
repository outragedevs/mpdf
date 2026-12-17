<#
.SYNOPSIS
  Register portable mPDF Windows Explorer right-click context menu entries.

.DESCRIPTION
  Adds mPDF context menu entries for PDF files (edit, print, save as non-editable PDF),
  images and text files (convert to PDF), and combining supported files (including mixed
  selections such as PDF + JPG + TXT). Never changes the default app for .pdf or any
  other file type.

  Uses dedicated mPDF.Portable.* registry verb keys so portable registration and cleanup
  never overwrite or delete MSI-installed PdfCraft.* entries. If an MSI installation
  already provides the context menu in the same scope, registration stops to avoid
  duplicate menu entries unless -Force is passed.

  By default registers for the current user (HKCU:\Software\Classes, no elevation needed).
  Use -AllUsers in an elevated PowerShell to register machine-wide (HKLM:\Software\Classes),
  for example on a Windows Server RDS host. With -AllUsers, mpdf.exe must sit in a local
  administrator-protected folder (such as C:\Program Files\Merkel\mPDF) that non-admin
  users can read and execute from but cannot modify, and portable mode markers (portable.txt
  and mPDF.portable) must be removed so each RDS user keeps private settings, logs and
  digital IDs in %APPDATA%\mPDF.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\register-context-menu.ps1
  powershell -ExecutionPolicy Bypass -File .\register-context-menu.ps1 -AllUsers
#>
param(
  [switch] $AllUsers,
  [string] $ExePath = (Join-Path $PSScriptRoot 'mpdf.exe'),
  [switch] $NoPdfMenu,
  [switch] $NoConvertMenu,
  [switch] $Force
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

if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
  throw "mpdf.exe not found at '$ExePath'. Run this script next to mpdf.exe or pass -ExePath."
}
$Exe = (Resolve-Path -LiteralPath $ExePath).Path
$Icon = "`"$Exe`",0"
$Ellipsis = [string][char]0x2026

$Root = if ($AllUsers) { [Microsoft.Win32.Registry]::LocalMachine } else { [Microsoft.Win32.Registry]::CurrentUser }
$ScopeLabel = if ($AllUsers) { 'HKLM (all users)' } else { 'HKCU (current user)' }

function Test-TrustedAdminSid([string] $Sid) {
  if ($Sid -in @(
    'S-1-5-18',                                                           # NT AUTHORITY\SYSTEM
    'S-1-5-32-544',                                                       # BUILTIN\Administrators
    'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'      # NT SERVICE\TrustedInstaller
  )) {
    return $true
  }
  # Domain Admins (-512) and Enterprise Admins (-519) in any AD domain SID.
  return ($Sid -match '^S-1-5-21(-\d+)+-(512|519)$')
}

function Assert-ProtectedMachinePath([string] $FilePath) {
  if ($FilePath.StartsWith('\\')) {
    throw "-AllUsers requires a local administrator-protected directory (not a network share: '$FilePath')."
  }
  $driveRoot = [System.IO.Path]::GetPathRoot($FilePath)
  if ([string]::IsNullOrEmpty($driveRoot)) {
    throw "-AllUsers requires a full local drive path (got '$FilePath')."
  }
  $driveInfo = New-Object System.IO.DriveInfo($driveRoot)
  if ($driveInfo.DriveType -ne [System.IO.DriveType]::Fixed) {
    throw "-AllUsers requires a local fixed drive (not $($driveInfo.DriveType): '$FilePath')."
  }
  $parentDir = Split-Path -Path $FilePath -Parent
  foreach ($marker in @('portable.txt', 'mPDF.portable')) {
    if (Test-Path -LiteralPath (Join-Path $parentDir $marker)) {
      throw "-AllUsers refused: '$marker' is present next to mpdf.exe. On a multi-user machine or RDS host, delete '$marker' first so each user keeps their own settings, recovery files and digital IDs in %APPDATA%\mPDF."
    }
  }
  if (Test-Path -LiteralPath (Join-Path $parentDir 'mPDFData')) {
    throw "-AllUsers refused: 'mPDFData' is present next to mpdf.exe. Unpack a fresh copy into the shared directory (never move an already-used portable folder with mPDFData) so private recovery snapshots, logs and digital IDs are never exposed to other users."
  }
  # Atomic write/delete/permission bits only — never composite flags like Modify or FullControl,
  # which include Read/Execute/Synchronize bits and would falsely reject ReadAndExecute.
  $directWriteMask =
    0x00000002 -bor # WriteData / CreateFiles
    0x00000004 -bor # AppendData / CreateDirectories
    0x00000010 -bor # WriteExtendedAttributes
    0x00000040 -bor # DeleteSubdirectoriesAndFiles
    0x00000100 -bor # WriteAttributes
    0x00010000 -bor # Delete
    0x00040000 -bor # ChangePermissions
    0x00080000 -bor # TakeOwnership
    0x10000000 -bor # GENERIC_ALL
    0x40000000      # GENERIC_WRITE
  # On ancestor directories (e.g. C:\Program Files or C:\), check bits that allow deleting,
  # renaming or taking ownership of the child subtree, without tripping on Windows' default
  # C:\ ACL where BUILTIN\Users has AppendData (create new sibling folders on the root drive).
  $rootAncestorWriteMask =
    0x00000002 -bor # WriteData / CreateFiles
    0x00000040 -bor # DeleteSubdirectoriesAndFiles
    0x00010000 -bor # Delete
    0x00040000 -bor # ChangePermissions
    0x00080000 -bor # TakeOwnership
    0x10000000 -bor # GENERIC_ALL
    0x40000000      # GENERIC_WRITE

  # Collect mpdf.exe, its parent directory, and every ancestor directory up to the drive root.
  $targets = New-Object System.Collections.Generic.List[object]
  $targets.Add(@{ Path = $FilePath; Mask = $directWriteMask })
  $cursor = $parentDir
  while ($cursor) {
    $nextParent = Split-Path -Path $cursor -Parent
    $isDriveRoot = [string]::IsNullOrEmpty($nextParent)
    $mask = if ($isDriveRoot) { $rootAncestorWriteMask } else { $directWriteMask }
    $targets.Add(@{ Path = $cursor; Mask = $mask })
    if ($isDriveRoot -or $nextParent -eq $cursor) { break }
    $cursor = $nextParent
  }

  foreach ($item in $targets) {
    $target = $item.Path
    $mask = $item.Mask
    # Reject symlinks, junctions and other reparse points so Explorer can never be redirected
    # outside the verified ACL chain.
    $fsItem = Get-Item -LiteralPath $target -Force
    if (($fsItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
      throw "-AllUsers refused: '$target' is a link or reparse point. Pass the real path in a local administrator-protected directory (e.g. C:\Program Files\Merkel\mPDF)."
    }
    $acl = Get-Acl -LiteralPath $target
    # Reject a non-admin file/directory owner, who can always grant themselves write access.
    $ownerSid = $null
    try {
      $ownerSid = ([System.Security.Principal.NTAccount]$acl.Owner).Translate([System.Security.Principal.SecurityIdentifier]).Value
    } catch {
      try { $ownerSid = ([System.Security.Principal.SecurityIdentifier]$acl.Owner).Value } catch { $ownerSid = $null }
    }
    if (-not $ownerSid -or -not (Test-TrustedAdminSid $ownerSid)) {
      throw "-AllUsers refused: '$target' is owned by a non-administrator ($($acl.Owner)). Move the portable folder to an administrator-protected directory (e.g. C:\Program Files\Merkel\mPDF) owned by Administrators/SYSTEM."
    }
    foreach ($rule in $acl.Access) {
      if ($rule.AccessControlType -ne [System.Security.AccessControl.AccessControlType]::Allow) { continue }
      # InheritOnly ACEs (such as CREATOR OWNER on C:\Program Files) do not grant access on this object itself.
      if (([int]$rule.PropagationFlags -band [int][System.Security.AccessControl.PropagationFlags]::InheritOnly) -ne 0) { continue }
      $rights = [int]$rule.FileSystemRights
      if (($rights -band $mask) -eq 0) { continue }
      $sid = $null
      try {
        $sid = $rule.IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value
      } catch {
        $sid = $null
      }
      if (-not $sid -or -not (Test-TrustedAdminSid $sid)) {
        throw "-AllUsers refused: '$target' grants modify or delete access to a non-administrator ($($rule.IdentityReference)). Move the portable folder to an administrator-protected directory (e.g. C:\Program Files\Merkel\mPDF) where standard users have Read & Execute only."
      }
    }
  }
}

if ($AllUsers) {
  Assert-ProtectedMachinePath $Exe
}

function Test-SubKeyExists($Hive, [string] $SubKey) {
  $existing = $Hive.OpenSubKey($SubKey, $false)
  if ($null -eq $existing) { return $false }
  $existing.Dispose()
  return $true
}

function Assert-NoMsiDuplicate([string[]] $MsiKeys) {
  if ($Force) { return }
  # Explorer merges HKCU and HKLM Software\Classes, so check both hives to avoid duplicate menu items.
  $hives = @(
    @{ Name = 'HKCU'; Root = [Microsoft.Win32.Registry]::CurrentUser },
    @{ Name = 'HKLM'; Root = [Microsoft.Win32.Registry]::LocalMachine }
  )
  foreach ($h in $hives) {
    foreach ($k in $MsiKeys) {
      if (Test-SubKeyExists $h.Root $k) {
        throw "An MSI installation of mPDF already registered context menu entries in $($h.Name) ($k). Uninstall the MSI first, or pass -Force to register portable entries alongside it."
      }
    }
  }
}

function Set-ShellVerb {
  param(
    [Parameter(Mandatory = $true)] [string] $SubKey,
    [Parameter(Mandatory = $true)] [string] $Label,
    [Parameter(Mandatory = $true)] [string] $Command,
    [Parameter(Mandatory = $true)] [string] $MultiSelectModel,
    [string] $AppliesTo = ''
  )
  # Use the .NET Registry API directly so '*' in Software\Classes\*\shell is never treated as a wildcard.
  $verbKey = $Root.CreateSubKey($SubKey)
  if ($null -eq $verbKey) { throw "Could not create registry key '$SubKey'." }
  try {
    $verbKey.SetValue('', $Label, [Microsoft.Win32.RegistryValueKind]::String)
    $verbKey.SetValue('Icon', $Icon, [Microsoft.Win32.RegistryValueKind]::String)
    $verbKey.SetValue('MultiSelectModel', $MultiSelectModel, [Microsoft.Win32.RegistryValueKind]::String)
    if ($AppliesTo) {
      $verbKey.SetValue('AppliesTo', $AppliesTo, [Microsoft.Win32.RegistryValueKind]::String)
    }
    $cmdKey = $verbKey.CreateSubKey('command')
    if ($null -eq $cmdKey) { throw "Could not create registry key '$SubKey\command'." }
    try {
      $cmdKey.SetValue('', $Command, [Microsoft.Win32.RegistryValueKind]::String)
    } finally {
      $cmdKey.Dispose()
    }
  } finally {
    $verbKey.Dispose()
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
    # SHCNE_ASSOCCHANGED (0x08000000), SHCNF_IDLIST (0x0000).
    [MpdfShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)
  } catch {
    # PowerShell Constrained Language Mode blocks Add-Type; registry keys are already written.
    Write-Warning "Could not notify Windows Explorer immediately ($($_.Exception.Message)). Registry entries were updated; sign out and back in or restart Explorer if the menu does not refresh at once."
  }
}

$msiKeys = @()
if (-not $NoPdfMenu) {
  $msiKeys += @(
    'Software\Classes\SystemFileAssociations\.pdf\shell\PdfCraft.Edit',
    'Software\Classes\SystemFileAssociations\.pdf\shell\PdfCraft.Print',
    'Software\Classes\SystemFileAssociations\.pdf\shell\PdfCraft.SaveFixed',
    'Software\Classes\SystemFileAssociations\.pdf\shell\PdfCraft.Combine',
    'Software\Classes\*\shell\PdfCraft.Combine'
  )
}
if (-not $NoConvertMenu) {
  foreach ($ext in @('.png', '.jpg', '.jpeg', '.tif', '.tiff', '.bmp', '.txt')) {
    $msiKeys += "Software\Classes\SystemFileAssociations\$ext\shell\PdfCraft.CreatePdf"
  }
}
Assert-NoMsiDuplicate $msiKeys

if (-not $NoPdfMenu) {
  Set-ShellVerb `
    -SubKey 'Software\Classes\SystemFileAssociations\.pdf\shell\mPDF.Portable.Edit' `
    -Label 'Mit mPDF bearbeiten' `
    -Command "`"$Exe`" `"%1`"" `
    -MultiSelectModel 'Document'

  Set-ShellVerb `
    -SubKey 'Software\Classes\SystemFileAssociations\.pdf\shell\mPDF.Portable.Print' `
    -Label "Mit mPDF drucken$Ellipsis" `
    -Command "`"$Exe`" --print `"%1`"" `
    -MultiSelectModel 'Single'

  Set-ShellVerb `
    -SubKey 'Software\Classes\SystemFileAssociations\.pdf\shell\mPDF.Portable.SaveFixed' `
    -Label "Als nicht bearbeitbares PDF speichern$Ellipsis" `
    -Command "`"$Exe`" --save-fixed `"%1`"" `
    -MultiSelectModel 'Single'

  $combineAppliesTo = @(
    'System.FileExtension:=".pdf"',
    'System.FileExtension:=".png"',
    'System.FileExtension:=".jpg"',
    'System.FileExtension:=".jpeg"',
    'System.FileExtension:=".tif"',
    'System.FileExtension:=".tiff"',
    'System.FileExtension:=".bmp"',
    'System.FileExtension:=".txt"'
  ) -join ' OR '

  Set-ShellVerb `
    -SubKey 'Software\Classes\*\shell\mPDF.Portable.Combine' `
    -Label "Dateien in mPDF kombinieren$Ellipsis" `
    -Command "`"$Exe`" --combine `"%1`"" `
    -MultiSelectModel 'Document' `
    -AppliesTo $combineAppliesTo
}

if (-not $NoConvertMenu) {
  foreach ($ext in @('.png', '.jpg', '.jpeg', '.tif', '.tiff', '.bmp')) {
    Set-ShellVerb `
      -SubKey "Software\Classes\SystemFileAssociations\$ext\shell\mPDF.Portable.CreatePdf" `
      -Label "In PDF mit mPDF umwandeln$Ellipsis" `
      -Command "`"$Exe`" --create-images `"%1`"" `
      -MultiSelectModel 'Single'
  }

  Set-ShellVerb `
    -SubKey 'Software\Classes\SystemFileAssociations\.txt\shell\mPDF.Portable.CreatePdf' `
    -Label "In PDF mit mPDF umwandeln$Ellipsis" `
    -Command "`"$Exe`" `"%1`"" `
    -MultiSelectModel 'Single'
}

Notify-ShellChange
Write-Output "Registered portable mPDF Explorer context menu in $ScopeLabel for $Exe."
