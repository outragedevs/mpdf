# mPDF – Administrations- und RDS-Leitfaden (Windows Server 2022 / 2025)

Dieser Leitfaden fasst Installation, Dateipfade, Diagnose und Betrieb von **mPDF** auf Windows-Terminalservern (RDS / Multi-User) zusammen.

## 1. Maschinenweite Installation (MSI)

Das MSI-Paket ist als Dual-Scope-Paket (`perUserOrMachine`) gebaut und installiert ohne Parameter standardmäßig **pro Benutzer** (`ALLUSERS=2`, `MSIINSTALLPERUSER=1`). Für RDS-Hosts muss bei der unbeaufsichtigten Installation deshalb immer **`ALLUSERS=1`** angegeben werden:

```powershell
msiexec /i mpdf-1.0.0-windows-x64.msi ALLUSERS=1 /qn
```

Standard-Installationspfad bei `ALLUSERS=1`: `C:\Program Files\Merkel\mPDF` (inkl. `mpdf.exe`, `mpdf-cli.exe` und `models\`).

### Optionale MSI-Eigenschaften

| Eigenschaft | Standard | Wirkung |
|---|---|---|
| `ALLUSERS=1` | *(pro Benutzer)* | Pflicht für maschinenweite RDS-Installation und stille Updates |
| `INSTALLFOLDER="<Pfad>"` | `C:\Program Files\Merkel\mPDF` | Abweichendes Zielverzeichnis |
| `INSTALLDESKTOPSHORTCUT=0` | `1` (an) | Kein Desktop-Symbol auf `C:\Users\Public\Desktop` |
| `INSTALLPDFCONTEXTMENU=0` | `1` (an) | Keine PDF-Rechtsklick-Einträge im Explorer |
| `INSTALLIMAGECONTEXTMENU=0` | `1` (an) | Kein Bild-zu-PDF-Rechtsklick-Eintrag im Explorer |

**Updates:** Ein neueres MSI ersetzt eine bestehende Installation (auch eine ältere PdfCraft-Installation) im selben Kontext automatisch; bei stillen RDS-Updates erneut `ALLUSERS=1 /qn` übergeben. Ein Wechsel zwischen Benutzer- und Maschinen-Installation erfordert zuerst die Deinstallation der alten Kopie.

**Wichtig zum Portable-ZIP auf RDS:** Der Portable-Modus (`portable.txt` bzw. `mPDF.portable` neben `mpdf.exe`) speichert Einstellungen, Wiederherstellungsdateien, Logs und lokale digitale IDs im gemeinsamen Ordner `mPDFData\` neben der Programmdatei und ist ausschließlich für Einzelbenutzer gedacht. Auf Mehrbenutzer-RDS-Hosts muss die MSI-Installation verwendet werden (oder `portable.txt` / `mPDF.portable` entfernt werden, bevor globale Kontextmenüs registriert werden).

## 2. Dateipfade und Profil-Verhalten (Roaming vs. Lokal)

| Zweck | Pfad (installierter Modus) | Roaming |
|---|---|---|
| Programmdateien | `C:\Program Files\Merkel\mPDF\` | Maschinenweit |
| Einstellungen & Zuletzt geöffnet | `%APPDATA%\mPDF\data\` (`app.ron`, `settings.lock`) | Roaming-Profil |
| Anwendungs-Logs | `%LOCALAPPDATA%\mPDF\logs\mpdf.log` | **Lokal** (kein Roaming) |
| Absturz-Wiederherstellung | `%LOCALAPPDATA%\mPDF\Recovery\` | **Lokal** (Benutzer + SYSTEM ACL) |
| Neu erzeugte lokale PFX-IDs | `%LOCALAPPDATA%\mPDF\Digital IDs\` | **Lokal** |
| Einzelinstanz-Sperre / IPC | `%LOCALAPPDATA%\mPDF\` | **Lokal** |

- **Log-Begrenzung:** Beim Start rotiert mPDF bis zu zwei Vorgänger (`mpdf.1.log`, `mpdf.2.log`). Jede Log-Datei ist auf **16 MiB** begrenzt (maximal 3 × 16 MiB pro Benutzer), sodass weder das Benutzerprofil noch das Laufwerk volllaufen.
- **Zertifikate:** Zertifikate aus dem Windows-Zertifikatsspeicher (`CurrentUser\My`) stehen direkt zum Signieren bereit, ohne Dateien zu kopieren.

## 3. Diagnose-Protokoll bei Bedarf einschalten

Im Normalbetrieb erzeugt mPDF **keine** Diagnose-Datei auf dem Desktop. Zur gezielten Analyse (z. B. Bildrate, CPU-Renderer, Speicherverhalten auf RDS) lässt sich das Diagnose-Log pro Benutzer aktivieren:

```powershell
setx PDFCRAFT_DIAGNOSTICS 1
```

Nach einmaligem Ab- und Wiederanmelden der Benutzersitzung schreibt mPDF die Messwerte (ohne Dokumentnamen oder Inhalte) nach `%USERPROFILE%\Desktop\mpdf.log` (Fallback: `%LOCALAPPDATA%\mPDF\logs\mpdf-diagnostics.log`, maximal **8 MiB**). Zum Abschalten:

```powershell
setx PDFCRAFT_DIAGNOSTICS 0
```

## 4. Netzwerk, Standard-App und Hinweise für den Betrieb

- **Kein Netzwerkverkehr:** mPDF führt weder Update-Prüfungen noch Telemetrie durch. Neue Versionen werden ausschließlich durch die Administration ausgerollt. Externe Links innerhalb eines PDFs öffnen den Standardbrowser erst nach Rückfrage.
- **Standard-App für `.pdf`:** Das MSI übernimmt die `.pdf`-Standardzuordnung nicht automatisch. Die Kontextmenü-Einträge werden unter `SystemFileAssociations\.pdf` registriert. Windows zeigt Benutzern nach der Installation einmalig den Hinweis, dass eine neue App `.pdf`-Dateien öffnen kann.
- **Mehrere Fenster:** Wenn ein Benutzer mehrere mPDF-Fenster gleichzeitig nutzt, sperrt das erste Fenster die Einstellungsdatei (`settings.lock`). Änderungen an Einstellungen, angehefteten Werkzeugen und der Liste *Zuletzt geöffnet* werden nur im primären Fenster gespeichert; wird dieses geschlossen, übernimmt das nächste Fenster automatisch.
- **Tab mit ungespeicherten Änderungen in neues Fenster ziehen:** Beim Herausziehen eines bearbeiteten Tabs in ein eigenes Fenster wird der Bearbeitungsverlauf (Rückgängig/Wiederholen) für diesen Tab geleert; beim ersten `Strg+S` fragt das neue Fenster vorsorglich nach dem Speicherort (*Speichern unter*), damit das Original im alten Fenster nicht unbemerkt überschrieben wird.
