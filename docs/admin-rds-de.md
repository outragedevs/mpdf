# mPDF – Administrations- und RDS-Leitfaden (Windows Server 2022 / 2025)

Dieser Leitfaden fasst Installation, Dateipfade, Diagnose und Betrieb von **mPDF** auf Windows-Terminalservern (RDS / Multi-User) zusammen.

## 1. Maschinenweite Installation (MSI)

Das MSI-Paket ist als Dual-Scope-Paket (`perUserOrMachine`) gebaut und installiert ohne Parameter standardmäßig **pro Benutzer** (`ALLUSERS=2`, `MSIINSTALLPERUSER=1`). Für RDS-Hosts muss bei der unbeaufsichtigten Installation deshalb immer **`ALLUSERS=1`** angegeben werden.

Da `/qn` keine UAC-Abfrage anzeigt, muss der Befehl in einer **als Administrator gestarteten PowerShell** oder über ein Softwareverteilungssystem mit Administrator-/SYSTEM-Rechten ausgeführt werden. **Wartungsfenster:** Vor stillen Updates auf RDS sollten Benutzer offene Dokumente speichern und mPDF in allen Sitzungen schließen (sonst kann der Restart Manager Prozesse beenden oder gesperrte Dateien erst beim nächsten Neustart ersetzen). Auf Terminalservern außerdem immer **`/norestart`** mitgeben, damit Windows Installer den Host nicht ungefragt neu startet, und über `Start-Process -Wait -PassThru` auf den Abschluss sowie den Exit-Code warten (`0` = erfolgreich, `3010` = erfolgreich mit ausstehendem Neustart für das Wartungsfenster, jeder andere Wert = Fehler):

```powershell
$msi = ".\mpdf-1.0.0-windows-x64.msi"  # Produktivpaket; Test-/CI-Pakete (*-test.<sha>-* / *-notemplates-*) nicht auf Produktivservern!
$p = Start-Process msiexec.exe -ArgumentList "/i `"$msi`" ALLUSERS=1 /qn /norestart" -Wait -PassThru
Write-Host "msiexec ExitCode: $($p.ExitCode)"   # interaktive Prüfung
# In einem Deployment-Skript stattdessen den Exit-Code zurückgeben:
# exit $p.ExitCode
```

> **Achtung bei Test- und Vorab-Paketen (`-test.<sha>` / `-notemplates`):** Windows Installer verwendet nur die numerische Version (`1.0.0`) und erlaubt Same-Version-Upgrades. Sowohl CI-Vorab-Pakete (z. B. `mpdf-1.0.0-test.abc12345-windows-x64.msi`) als auch lokale Builds ohne Vorlagen (z. B. `mpdf-1.0.0-notemplates-windows-x64.msi`) überschreiben eine bestehende Produktivinstallation derselben Version `1.0.0` stillschweigend und entfernen damit Kanzlei-Vorlagen (Deckblatt/Stempel). Keines dieser Pakete ist für Produktivserver bestimmt.

Standard-Installationspfad bei einer **Neuinstallation** mit `ALLUSERS=1`: `C:\Program Files\Merkel\mPDF` (inkl. `mpdf.exe`, `mpdf-cli.exe` und `models\`). Bei einer Aktualisierung ohne explizites `INSTALLFOLDER` behält das MSI automatisch das bisherige Installationsverzeichnis bei.

### Optionale MSI-Eigenschaften

Bei Updates übernimmt das MSI für Desktop-Symbol und Kontextmenüs standardmäßig den Zustand der bestehenden Installation (Ausnahmen: beim Umstieg von PdfCraft wird nach `mPDF.lnk` statt `PdfCraft.lnk` gesucht, und Updates aus sehr alten Versionen vor Einführung des jeweiligen Kontextmenüs aktivieren es wie bei einer Neuinstallation). Für ein reproduzierbares Ergebnis bei automatisierten Rollouts deshalb explizit `0` oder `1` übergeben.

| Eigenschaft | Standard (Neuinstallation) | Wirkung |
|---|---|---|
| `ALLUSERS=1` | *(pro Benutzer)* | Pflicht für maschinenweite RDS-Installation und stille Updates |
| `INSTALLFOLDER="<Pfad>"` | `C:\Program Files\Merkel\mPDF` | Abweichendes Zielverzeichnis (überschreibt auch bei Updates das gemerkte Ziel) |
| `INSTALLDESKTOPSHORTCUT=0` | `1` (an) | Kein Desktop-Symbol auf `C:\Users\Public\Desktop` |
| `INSTALLPDFCONTEXTMENU=0` | `1` (an) | Keine PDF-Rechtsklick-Einträge im Explorer |
| `INSTALLIMAGECONTEXTMENU=0` | `1` (an) | Kein Bild-zu-PDF-Rechtsklick-Eintrag im Explorer |

**Updates und Ablösung von PdfCraft:** Ein neueres MSI ersetzt eine bestehende Installation (auch eine ältere PdfCraft-Installation) im selben Kontext automatisch; bei stillen RDS-Updates erneut `ALLUSERS=1 /qn /norestart` übergeben. Ein Wechsel zwischen Benutzer- und Maschinen-Installation erfordert zuerst die Deinstallation der alten Kopie. **Wichtig auf RDS:** Wenn zuvor einzelne Benutzer mPDF oder PdfCraft im Benutzerkontext installiert haben, erkennt ein als Administrator/`SYSTEM` gestartetes `ALLUSERS=1`-Setup diese fremden Benutzer-Installationen nicht automatisch (`HKCU` prüft nur das ausführende Konto) – sie müssen vor der Umstellung in den jeweiligen Benutzerkonten deinstalliert werden. **Hinweis:** Beim Umstieg von PdfCraft auf mPDF werden Einstellungen, angeheftete Werkzeuge und die Liste *Zuletzt geöffnet* nicht übernommen – mPDF startet pro Benutzer mit einer eigenen, frischen Konfiguration unter `mPDF`.

### Deinstallation (MSI)

Eine maschinenweite Installation wird in einer erhöhten PowerShell am zuverlässigsten über den jeweiligen `ProductCode` der installierten Version (aus `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\`, bei 32-Bit-Paketen unter `HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\`) still entfernt – ebenfalls mit `/norestart`:

```powershell
# ProductCode der installierten mPDF-Version abfragen:
$entry = Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*" |
    Where-Object { $_.DisplayName -eq "mPDF" }
$p = Start-Process msiexec.exe -ArgumentList "/x $($entry.PSChildName) /qn /norestart" -Wait -PassThru
# Alternativ mit genau derselben MSI-Datei der installierten Version (eine neuere MSI liefert ExitCode 1605):
# $p = Start-Process msiexec.exe -ArgumentList "/x `"$msi`" /qn /norestart" -Wait -PassThru
Write-Host "msiexec ExitCode: $($p.ExitCode)"
```

Benutzerbezogene Daten (`%APPDATA%\mPDF\` und `%LOCALAPPDATA%\mPDF\`) bleiben bei der Deinstallation bewusst erhalten und können bei Bedarf pro Benutzerprofil bereinigt werden.

### Portable-ZIP auf RDS und Umstieg auf MSI

Der Portable-Modus (`portable.txt` bzw. `mPDF.portable` neben `mpdf.exe`) speichert Einstellungen, Wiederherstellungsdateien, Logs und lokale digitale IDs im gemeinsamen Ordner `mPDFData\` neben der Programmdatei und ist ausschließlich für Einzelbenutzer gedacht. Auf Mehrbenutzer-RDS-Hosts muss die MSI-Installation verwendet werden.

Falls ausnahmsweise ein entpacktes ZIP maschinenweit bereitgestellt wird:

1. Eine **frisch entpackte** Kopie (ohne vorhandenen `mPDFData`-Ordner) in einem eigenen lokalen, für normale Benutzer schreibgeschützten Programmordner ablegen (z. B. `C:\Program Files\Merkel\mPDF-Portable` – nicht im späteren MSI-Zielverzeichnis `C:\Program Files\Merkel\mPDF`, kein Download-Ordner, kein Netzlaufwerk).
2. Die Marker-Dateien `portable.txt` und ggf. `mPDF.portable` löschen, damit jeder Benutzer eigene private Daten in `%APPDATA%\mPDF` und `%LOCALAPPDATA%\mPDF` erhält.
3. Eventuell vorhandene MSI-Kontextmenü-Einträge von mPDF/PdfCraft zuvor über das MSI entfernen (`register-context-menu.ps1` bricht sonst wegen Konflikt ab).
4. Das neben `mpdf.exe` liegende Skript `register-context-menu.ps1` als Administrator mit `-AllUsers` gemäß der geltenden PowerShell-Execution-Policy ausführen (siehe [Anleitung im ZIP](../packaging/windows/portable.txt)). **Hinweis zu WDAC / AppLocker:** `register-context-menu.ps1` und `unregister-context-menu.ps1` benötigen PowerShell im Modus **`FullLanguage`**; ist `ConstrainedLanguage` erzwungen, müssen die Skripte aus einem freigegebenen bzw. signierten Pfad laufen – ansonsten direkt das MSI verwenden.

**Umstieg von Portable-ZIP auf MSI:** Vor dem Wechsel auf das MSI eine maschinenweite Portable-Registrierung als Administrator mit `powershell -ExecutionPolicy Bypass -File .\unregister-context-menu.ps1 -AllUsers` entfernen (`HKLM`). Haben einzelne Benutzer das Portable-Kontextmenü zusätzlich im eigenen Benutzerkonto registriert (`HKCU`), muss `unregister-context-menu.ps1` ohne `-AllUsers` in jedem betroffenen Benutzerkonto ausgeführt werden – andernfalls zeigt der Explorer nach der MSI-Installation doppelte Kontextmenü-Einträge. Falls ein Ordner `mPDFData\` existiert, vor dem Entfernen prüfen und ggf. darin gespeicherte PFX-Signaturschlüssel (`Digital IDs\`) oder Wiederherstellungsdateien (`Recovery\`) geschützt sichern. Falls die bisherige Portable-Kopie im späteren MSI-Zielverzeichnis (`C:\Program Files\Merkel\mPDF`) lag, diesen Ordner danach **vor** der MSI-Installation leeren (niemals nach der MSI-Installation löschen). Falls Benutzer außerdem `mPDF.Portable` als Standard-App für `.pdf` eingerichtet hatten, nach der MSI-Installation die `.pdf`-Zuordnung auf das installierte mPDF (bzw. per GPO auf `PdfCraft.Document`) umstellen und die `mPDF.Portable`-Registrierung gemäß [Anleitung im ZIP](../packaging/windows/portable.txt) entfernen, bevor ein getrennter Portable-Ordner gelöscht wird. Einstellungen aus `mPDFData\` werden beim Umstieg nicht automatisch in die Benutzerprofile übernommen.

## 2. Dateipfade und Profil-Verhalten (Roaming vs. Lokal)

Die Spalte *Profil* gilt für klassische Windows-Roaming-Profile (bei denen `%LOCALAPPDATA%` lokal bleibt). Bei Profil-Containern (z. B. **FSLogix**) werden auch `%LOCALAPPDATA%`-Pfade im Container gespeichert, sofern sie nicht per `redirections.xml` ausgeschlossen sind.

| Zweck | Pfad (installierter Modus) | Profil (klassisches Roaming) |
|---|---|---|
| Programmdateien | `C:\Program Files\Merkel\mPDF\` *(Neuinstallation; bei Updates das bestehende Verzeichnis)* | Maschinenweit |
| Einstellungen & Zuletzt geöffnet | `%APPDATA%\mPDF\data\` (`app.ron`, `settings.lock`) | Roaming (`%APPDATA%`) |
| Anwendungs-Logs | `%LOCALAPPDATA%\mPDF\logs\mpdf.log` | **Lokal** (`%LOCALAPPDATA%`) |
| Absturz-Wiederherstellung | `%LOCALAPPDATA%\mPDF\Recovery\` | **Lokal** (nutzt die Standard-Profilrechte von `%LOCALAPPDATA%`: Benutzer, SYSTEM, Administratoren; nur im portablen Modus schränkt mPDF `mPDFData\Recovery\` zusätzlich auf Benutzer + SYSTEM ein) |
| Neu erzeugte lokale PFX-IDs | `%LOCALAPPDATA%\mPDF\Digital IDs\` | **Lokal** |
| Bild-Zwischenablage (Originalformat) | `%LOCALAPPDATA%\mPDF\Clipboard\` | **Lokal** |
| Einzelinstanz-Sperre / IPC | `%LOCALAPPDATA%\mPDF\` | **Lokal** |

- **Log-Begrenzung:** Jeder Programmstart rotiert bis zu zwei Vorgänger (`mpdf.1.log`, `mpdf.2.log`) und begrenzt seine eigene Log-Datei auf höchstens **16 MiB** (im regulären Einzelbetrieb bis zu 3 × 16 MiB pro Benutzer). **Tipp für den Support:** Nach einem Fehler alle drei Dateien zeitnah einsammeln, da jeder weitere Programmstart die Logs rotiert und die älteste Datei verdrängt.
- **Zertifikate:** Unterstützte Signaturzertifikate im Windows-Zertifikatsspeicher (`CurrentUser\My`) mit zugreifbarem privatem Schlüssel (CNG) stehen direkt zum Signieren bereit, ohne Dateien zu kopieren; reine Anmelde- oder Verschlüsselungszertifikate werden dabei herausgefiltert.

## 3. Diagnose-Protokoll bei Bedarf einschalten

Im Normalbetrieb erzeugt mPDF **keine** Diagnose-Datei auf dem Desktop. Zur gezielten Analyse (z. B. Bildrate, CPU-Renderer, Speicherverhalten auf RDS) lässt sich das Diagnose-Log für das betroffene Benutzerkonto einschalten – **direkt in einer normalen (nicht erhöhten) Eingabeaufforderung/PowerShell dieses Benutzers** (nicht als Administrator oder `SYSTEM`, da `setx` ohne `/M` die Variable für das aktuelle Konto speichert):

```powershell
setx PDFCRAFT_DIAGNOSTICS 1
```

Nach einmaligem Ab- und Wiederanmelden dieser Benutzersitzung schreibt mPDF die Messwerte (ohne Dokumentnamen oder Inhalte) als `mpdf.log` auf den **tatsächlichen Desktop des Benutzers** (über den Windows-Known-Folder-Pfad, also auch bei aktivierter Ordnerumleitung; sonst `%USERPROFILE%\Desktop\mpdf.log`; Fallback bei nicht beschreibbarem Desktop: `%LOCALAPPDATA%\mPDF\logs\mpdf-diagnostics.log`, Größenlimit **8 MiB** pro Prozess). Der tatsächlich gewählte Pfad wird zusätzlich im normalen Anwendungs-Log (`%LOCALAPPDATA%\mPDF\logs\mpdf.log`) vermerkt – **nicht verwechseln:** die Datei auf dem Desktop enthält die Leistungsdiagnose, `%LOCALAPPDATA%\mPDF\logs\mpdf.log` hingegen das allgemeine Anwendungs- und Fehlerprotokoll.

Zum Abschalten im selben Benutzerkonto (ebenfalls erst nach erneutem Ab- und Anmelden bzw. Neustart der Sitzung wirksam – wahlweise Wert entfernen oder auf `0` setzen):

```powershell
reg delete HKCU\Environment /v PDFCRAFT_DIAGNOSTICS /f
# oder alternativ explizit deaktivieren:
# setx PDFCRAFT_DIAGNOSTICS 0
```

## 4. Netzwerk, Standard-App und Hinweise für den Betrieb

- **Kein Netzwerkverkehr:** mPDF führt weder Update-Prüfungen noch Telemetrie durch. Neue Versionen werden ausschließlich durch die Administration ausgerollt. Externe Links innerhalb eines PDFs öffnen den Standardbrowser erst nach Rückfrage.
- **Standard-App für `.pdf` (Einzelbenutzer & GPO für alle Benutzer):** Das MSI übernimmt die `.pdf`-Standardzuordnung nicht automatisch, sondern registriert mPDF unter der ProgID **`PdfCraft.Document`** in *Öffnen mit*, in den Windows-*Standard-Apps* sowie über `SystemFileAssociations\.pdf` im Kontextmenü. Je nach Gruppenrichtlinie (z. B. `NoNewAppAlert`) zeigt Windows Benutzern nach der Installation einmalig den Hinweis auf die neue App an oder unterdrückt ihn.
  Um mPDF auf einem RDS-Host **für alle Benutzer als Standard-App für `.pdf`** vorzugeben:
  1. Auf einem Referenz-RDS-Host nach der `ALLUSERS=1`-Installation mPDF einmalig für `.pdf` als Standard-App auswählen und die Zuordnung exportieren (`dism /Online /Export-DefaultAppAssociations:C:\Install\AppAssoc-mPDF.xml`) – **wichtig:** die exportierte XML anschließend auf den `.pdf`-Eintrag kürzen (oder diesen gezielt in eine bestehende Zuordnungs-XML übernehmen), da `dism` alle Standard-Apps der Referenzmaschine exportiert und eine ungekürzte Datei sonst bei der Anmeldung auch Browser-, Mail- und andere Zuordnungen der Benutzer überschreibt – oder direkt eine minimale XML-Datei nur für `.pdf` anlegen:
     ```xml
     <?xml version="1.0" encoding="UTF-8"?>
     <DefaultAssociations>
       <Association Identifier=".pdf" ProgId="PdfCraft.Document" ApplicationName="mPDF" />
     </DefaultAssociations>
     ```
  2. Die XML-Datei auf einer für Computerkonten lesbaren Freigabe (oder lokal auf jedem RDS-Host) ablegen und per Gruppenrichtlinie unter *Computerkonfiguration → Administrative Vorlagen → Windows-Komponenten → Datei-Explorer → Konfigurationsdatei für Standardzuordnungen festlegen* (engl. *Set a default associations configuration file*) eintragen. Windows wendet die Zuordnung bei der Anmeldung auf die Benutzerprofile an.
- **Mehrere Fenster:** Wenn ein Benutzer mehrere mPDF-Fenster gleichzeitig nutzt, sperrt das erste Fenster die Einstellungsdatei (`settings.lock`). Änderungen an Einstellungen, angehefteten Werkzeugen und der Liste *Zuletzt geöffnet* werden nur im primären Fenster gespeichert; wird dieses geschlossen, übernimmt das nächste Fenster automatisch.
- **Tab mit ungespeicherten Änderungen in neues Fenster ziehen:** Beim Herausziehen eines unverschlüsselten, bearbeiteten Tabs in ein eigenes Fenster wird der Bearbeitungsverlauf (Rückgängig/Wiederholen) für diesen Tab geleert; beim ersten `Strg+S` fragt das neue Fenster vorsorglich nach dem Speicherort (*Speichern unter*), damit das Original im alten Fenster nicht unbemerkt überschrieben wird. Verschlüsselte PDFs mit ungespeicherten Änderungen müssen vor dem Herausziehen im bisherigen Fenster gespeichert werden.
