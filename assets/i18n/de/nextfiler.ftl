# Term list for the German catalog (policy 3.2).
# Every term of docs/dev/glossary.md "UI terms", then the common verbs. A term follows what Windows
# Explorer calls the same thing, unless the glossary's Notes say NextFiler means something else.
#
# pane = Bereich
# details pane = Detailbereich
# preview = Vorschau
# Preview Pane = Vorschaufenster
# tab = Registerkarte
# tree = Baumansicht
# file list = Dateiliste
# standard folders = Standardordner
# address bar = Adressleiste
# folder bar = Ordnerleiste
# drive = Laufwerk
# status bar = Statusleiste
# toolbar = Symbolleiste
# Home = Start
# bookmark = Lesezeichen
# Pinned = Angeheftet
# synced folder = synchronisierter Ordner
# tag = Tag (das Tag, die Tags)
# temporary tag = temporäres Tag
# mark = Markierung; to mark = markieren
# selection = Auswahl; to select = auswählen (never "markieren": a mark is not the selection)
# job = Auftrag
# Job List = Auftragsliste
# attention = Hinweise
# Recycle Bin = Papierkorb
# Virtual Trash = Virtueller Papierkorb
# trash (of a cloud service) = Papierkorb
# permanently delete = endgültig löschen
# Undo = Rückgängig
# Redo = Wiederholen
# Restore = Wiederherstellen
# archive = Archiv
# compress = komprimieren
# extract = extrahieren
# expand (a tree node) = erweitern
# collapse (a tree node) = reduzieren
# batch rename = Mehrfachumbenennung
# rename = umbenennen
# connect = verbinden; connection = Verbindung
# credentials = Anmeldeinformationen
# private key = privater Schlüssel
# SSH agent = SSH-Agent
# host key = Hostschlüssel
# server certificate = Serverzertifikat
# anonymous connection = anonyme Verbindung
# sign in = anmelden
# sign out = abmelden
# incremental search = inkrementelle Suche
# search = suchen; Suche
# filter = Filter
# instant filter (also "quick filter") = Schnellfilter
# held filter = beibehaltener Filter
# saved filter = gespeicherter Filter
# unattended = unbeaufsichtigt
# edit in place = direkte Bearbeitung
# command bar = Befehlsleiste
# mask = Maske
# exclude = ausschließen
# sort = sortieren
# group = gruppieren
# hidden files = ausgeblendete Dateien
# key bindings = Tastenbelegung
# keyboard shortcuts = Tastenkombinationen
# create shortcut = Verknüpfung erstellen
# user command = Benutzerbefehl
# alias = Alias
# command palette = Befehlspalette
# viewer = Betrachter
# editor = Editor
# diff tool = Vergleichstool
# network drive = Netzlaufwerk
# properties = Eigenschaften
# settings = Einstellungen
# default = Standard
# item = Element
# new folder = neuer Ordner
#
# file = Datei
# folder = Ordner
# copy = kopieren
# move = verschieben
# cut = ausschneiden
# paste = einfügen
# delete = löschen
# overwrite = überschreiben
# skip = überspringen
# open = öffnen
# save = speichern
# browse = durchsuchen
# OK = OK
# Cancel = Abbrechen
# Close = Schließen
# Apply = Übernehmen
# tab set = Registerkartengruppe
# duplicate (make a copy) = duplizieren
# lift (folder contents) = hochziehen
# token (of batch rename) = Platzhalter
# endpoint = Endpunkt
# mount (as a drive letter) = bereitstellen
# safely remove (a drive) = sicher entfernen
# place / location (Go to place, Go to location) = Ort / Speicherort
# upload = hochladen
# download = herunterladen
# sweep (dead tag assignments) = bereinigen
# add to Pinned = anheften
# bulk create = mehrere Dateien erstellen
# slideshow = Diashow
# single pane / dual pane = Einzelbereich / Zweibereichsansicht
# shift (a timestamp) = anpassen (not "verschieben", which is move)
# remote file = Remotedatei
# Folder Tree (menu) = Ordnerbaum
# checked (a list item, which is a mark) = markiert
# checked (a check box of a dialog) = aktiviert
# operation = Vorgang
# retry = Erneut versuchen
# backup (settings category) = Sicherung
# system tray = Infobereich
# verification = Überprüfung
# icons = Symbole
# drag and drop = Drag-and-Drop
# permissions = Berechtigungen
# theme / font / appearance = Design / Schriftart / Darstellung
# domain / share (SMB) = Domäne / Freigabe
# reconnect / disconnected = Erneut verbinden / Getrennt
# date created / date modified / date taken = Erstellungsdatum / Änderungsdatum / Aufnahmedatum
# counter / step / pad = Zähler / Schrittweite / auffüllen
# find / replace with = Suchen / Ersetzen durch
# quota = Kontingent
# pattern = Muster
# volume label = Datenträgerbezeichnung
# shared link = Freigabelink
# split / join = teilen / zusammenfügen
# Continue = Fortsetzen
# Advanced = Erweitert
# password = Kennwort
# file folder (type) = Dateiordner
# hard link / junction / symbolic link = Hardlink / Junction / symbolischer Link
# Tools (menu) = Extras
# unmount = Bereitstellung aufheben
# encoding = Zeichencodierung
# Operation Log = Vorgangsprotokoll
# Notification History = Benachrichtigungsverlauf
# clipboard history = Zwischenablageverlauf
# presets = Voreinstellungen
# Linked Navigation Sync = Navigationssynchronisierung
# prefix / suffix / digits / extension = Präfix / Suffix / Stellen / Erweiterung
#
# Key names stay as the key bindings and the keyboard shortcut list spell them, which is code:
# Ctrl, Shift, Alt, Esc, Enter, Delete, Backspace (policy 4.1).

menu-file = Datei(&F)
menu-register-folder = Zu Lesezeichen hinzufügen(&B)
menu-unregister-folder = Aus Lesezeichen entfernen(&B)
menu-pin-add = Anheften(&P)
menu-pin-remove = Anheftung entfernen(&P)
menu-show-registered-folders = Lesezeichen(&L)
menu-tags-submenu = Tags(&G)
menu-tags-clear = Alle Tags entfernen(&C)
menu-tags-new-temporary = In neuem temporären Tag gruppieren(&T)
menu-tags-manage = Tags verwalten(&M)...
menu-tags-rules = Regeln für automatisches Tagging(&R)...
menu-tags-sweep = Fehlende Zuweisungen bereinigen(&W)...
menu-tags-empty = Keine Tags
tags-menu-truncated = { $count } weitere nicht angezeigt
toast-tags-disabled = Datei-Tags sind deaktiviert (Einstellungen > Ansicht > Datei-Tags)
toast-tags-recycle-bin = Elemente im Papierkorb können nicht mit Tags versehen werden
toast-tags-no-target = Nichts zum Taggen
toast-tags-save-failed = Die Tags konnten nicht gespeichert werden; die Änderung geht verloren.
toast-tags-sweep-none = Keine Zuweisungen zu bereinigen
toast-tags-sweep-done = { $count ->
    [one] { $count } Zuweisung bereinigt
   *[other] { $count } Zuweisungen bereinigt
}
toast-tag-temporary-created = { $count ->
    [one] { $count } Element im temporären Tag „{ $name }“ gruppiert (wird beim Beenden verworfen)
   *[other] { $count } Elemente im temporären Tag „{ $name }“ gruppiert (wird beim Beenden verworfen)
}
toast-folder-registered = Zu Lesezeichen hinzugefügt
toast-folder-unregistered = Aus Lesezeichen entfernt
toast-pinned-added = Angeheftet
toast-pinned-removed = Anheftung entfernt
toast-pinned-removed-count = { $count } Anheftungen entfernt
toast-no-registered-folders = Keine Lesezeichen
toast-readonly-location = Dieser Ort ist schreibgeschützt
toast-synthetic-view-not-writable = In Suchergebnissen oder Tag-Ansichten können keine Elemente erstellt oder dupliziert werden
toast-duplicate-parent-unknown = Duplizieren nicht möglich: Der übergeordnete Ordner einiger Elemente konnte nicht ermittelt werden
toast-duplicate-invalid-count = Die Anzahl der Kopien kann nicht gelesen werden: „{$count}“ (geben Sie eine ganze Zahl von 1 bis {$max} ein)
toast-transfer-masked-into-self = Ein Ordner mit angewendetem beibehaltenem Filter kann nicht in sich selbst oder in seine Unterordner übertragen werden
toast-transfer-excluded-into-self = Ein Ordner mit Ausschlüssen kann nicht in sich selbst oder in seine Unterordner kopiert oder verschoben werden
toast-rename-pinned = Angeheftete Elemente können nicht umbenannt werden
toast-rename-synced-root = Synchronisierte Ordner können hier nicht umbenannt werden
toast-synced-root-not-movable = Synchronisierte Ordner können hier nicht verschoben werden
toast-rename-scattered = Elemente auf verschiedenen Diensten oder Verbindungen können nicht gemeinsam umbenannt werden
toast-move-into-new-folder-failed = Die ausgewählten Elemente konnten nicht verschoben werden
toast-compress-unsupported = Komprimieren wird an diesem Ort nicht unterstützt
toast-virtual-trash-not-created = Der Virtuelle Papierkorb wurde noch nicht verwendet. Beim Löschen von einem Ort ohne Papierkorb werden Elemente hierher verschoben.
toast-compress-no-parent = Ein Stammverzeichnis kann nicht komprimiert werden: Es gibt keinen übergeordneten Ordner für das Archiv
toast-compress-scattered = Elemente in verschiedenen Ordnern können nicht gemeinsam komprimiert werden
toast-compress-dest-is-source = Der Name eines Elements, das komprimiert wird, kann nicht verwendet werden
toast-compress-password-unsupported = {$format} unterstützt keine Kennwörter; entfernen Sie das Kennwort oder wählen Sie ein Format, das Kennwörter unterstützt
toast-extract-unsupported = Extrahieren wird an diesem Ort nicht unterstützt
toast-split-unsupported = Teilen wird an diesem Ort nicht unterstützt
toast-split-needs-single-file = Wählen Sie eine einzelne Datei zum Teilen aus
toast-split-invalid-size = Die Teilgröße kann nicht gelesen werden: {$size}
toast-join-unsupported = Zusammenfügen wird an diesem Ort nicht unterstützt
toast-join-needs-single-file = Wählen Sie ein einzelnes Teil zum Zusammenfügen aus
toast-join-not-a-part = Kein nummeriertes Teil (.001, .002, ...): {$name}
toast-attr-unsupported = Das Ändern von Attributen wird an diesem Ort nicht unterstützt
toast-unblock-unsupported = Entsperren wird an diesem Ort nicht unterstützt
toast-unblock-done = { $count ->
    [one] { $count } Element entsperrt
   *[other] { $count } Elemente entsperrt
}
toast-properties-unsupported = Das Anzeigen von Eigenschaften wird an diesem Ort nicht unterstützt
toast-timestamp-unsupported = Das Ändern von Zeitstempeln wird an diesem Ort nicht unterstützt
toast-timestamp-shift-skipped = { $count ->
    [one] Der Zeitstempel von { $count } Element konnte nicht angepasst werden (der ursprüngliche Zeitstempel ist unbekannt, oder das Ergebnis liegt außerhalb des unterstützten Bereichs)
   *[other] Die Zeitstempel von { $count } Elementen konnten nicht angepasst werden (der ursprüngliche Zeitstempel ist unbekannt, oder das Ergebnis liegt außerhalb des unterstützten Bereichs)
}
toast-undo-nothing = Nichts mehr rückgängig zu machen
toast-redo-nothing = Nichts mehr zu wiederholen
toast-undo-not-reversible = Der letzte Vorgang kann nicht rückgängig gemacht werden
toast-redo-not-reversible = Dieser Vorgang kann nicht wiederholt werden
toast-undo-links-overwritten = { $count ->
    [one] { $count } Link beibehalten, der Elemente überschrieben hat
   *[other] { $count } Links beibehalten, die Elemente überschrieben haben
}
toast-undo-target-missing = Ziel nicht gefunden; dieser Vorgang wurde aus dem Verlauf entfernt
toast-redo-target-missing = Ziel nicht gefunden; dieser Vorgang wurde aus dem Verlauf entfernt
toast-undo-selective-changed = Der Verlauf hat sich geändert, daher wurden die ausgewählten Vorgänge nicht rückgängig gemacht
toast-undo-selective-busy = Ein anderer Rückgängig- oder Wiederholen-Vorgang läuft noch, daher wurden die ausgewählten Vorgänge nicht rückgängig gemacht
toast-undo-selective-done = { $count ->
    [one] { $count } Vorgang rückgängig gemacht
   *[other] { $count } Vorgänge rückgängig gemacht
}
toast-undo-selective-stopped = Angehalten: { $done } von { $total } Vorgängen rückgängig gemacht
# A second Recycle Bin operation that arrived while the shell's dialog of another one was open (#3092)
toast-recycle-bin-shell-op-busy = Nicht ausgeführt: Ein anderer Papierkorb-Vorgang wartet auf sein Dialogfeld. Schließen Sie dieses Dialogfeld und versuchen Sie es erneut
toast-clipboard-cut-local-only = Nur lokale Dateien können in die Zwischenablage ausgeschnitten werden
toast-clipboard-copy-unsupported = Diese Elemente können nicht in die Zwischenablage kopiert werden
toast-clipboard-failed = Die Zwischenablage konnte nicht gesetzt werden
toast-virtual-entries-failed = Die zu übertragenden Elemente konnten nicht aufgelistet werden
# Elemente, die ein Ziehen oder Kopieren in die Zwischenablage an eine andere App auslässt, weil ihr Name im Zielordner dieser App nicht verwendet werden kann (#3235). $name ist das erste davon, mit seiner Stelle innerhalb der gezogenen Elemente (etwa "folder\..\x.bat").
toast-virtual-entries-omitted = { $count ->
    [one] „{$name}“ wurde nicht übergeben: Der Name kann im Zielordner nicht verwendet werden
   *[other] {$count} Elemente, etwa „{$name}“, wurden nicht übergeben: Ihre Namen können im Zielordner nicht verwendet werden
}
toast-create-dirs-done = { $created } Ordner erstellt
toast-create-dirs-done-skipped = { $created } Ordner erstellt ({$skipped} übersprungen)
toast-create-dirs-partial = Erstellt: {$created}, übersprungen: {$skipped}, fehlgeschlagen: {$failed}: {$first} ({$reason})
toast-create-dirs-invalid = Ungültiger Ordnername: {$item}
toast-create-dirs-empty = Kein Ordnername zum Erstellen
toast-create-dirs-move-needs-single = Das Verschieben der Auswahl ist nur beim Erstellen eines einzelnen Ordners verfügbar
toast-path-copied = In die Zwischenablage kopiert ({$count})
toast-path-copied-short-fallback = { $fallback ->
    [one] In die Zwischenablage kopiert ({$count}). {$fallback} Pfad konnte nicht in die 8.3-Form umgewandelt werden und wurde unverändert kopiert
   *[other] In die Zwischenablage kopiert ({$count}). {$fallback} Pfade konnten nicht in die 8.3-Form umgewandelt werden und wurden unverändert kopiert
}
toast-dir-tree-copied = Ordnerstruktur kopiert ({$count})
toast-dir-tree-copied-partial = { $unreadable ->
    [one] Ordnerstruktur kopiert ({$count}). { $unreadable } Ordner konnte nicht gelesen werden und ist nicht enthalten
   *[other] Ordnerstruktur kopiert ({$count}). { $unreadable } Ordner konnten nicht gelesen werden und sind nicht enthalten
}
toast-dir-tree-empty = Es sind keine Ordner zum Kopieren vorhanden
toast-clipboard-paste-failed = An diesem Ort kann nicht eingefügt werden
toast-clipboard-paste-fetch-failed = Die einzufügenden Daten konnten nicht abgerufen werden
toast-paste-into-folder-unavailable = Wählen Sie in der Liste einen einzelnen Ordner zum Einfügen aus
toast-shortcut-local-only = Verknüpfungen können nur in lokalen Ordnern erstellt werden
toast-link-local-only = Links können nur zwischen lokalen Ordnern erstellt werden
toast-new-local-only = Vorlagen können nur in lokalen Ordnern verwendet werden
toast-smart-paste-local-only = Dateien können nur in lokalen Ordnern aus Text oder Bildern erstellt werden
toast-smart-paste-unsupported-image = Dieses Bildformat kann nicht eingefügt werden
toast-bulk-create-local-only = Mehrere Dateien können nur in lokalen Ordnern erstellt werden
toast-bulk-create-done = { $created ->
    [one] { $created } Datei erstellt
   *[other] { $created } Dateien erstellt
}
toast-bulk-create-partial = Erstellt: {$created}, fehlgeschlagen: {$failed}: {$first} ({$reason})
bulk-create-title = Mehrere Dateien erstellen
bulk-create-kind-label = Typ:
bulk-create-kind-empty = Leere Datei
new-file-default-name = Neue Datei
bulk-create-prefix-label = Präfix:
bulk-create-suffix-label = Suffix:
bulk-create-start-label = Start:
bulk-create-width-label = Stellen:
bulk-create-count-label = Anzahl:
bulk-create-ext-label = Erweiterung:
bulk-create-col-name = Name
bulk-create-col-status = Status
bulk-create-status-create = Erstellen
bulk-create-status-exists = Bereits vorhanden
bulk-create-status-invalid = Ungültiger Name
bulk-create-summary-ok = { $count ->
    [one] {$count} Datei wird erstellt
   *[other] {$count} Dateien werden erstellt
}
bulk-create-summary-blocked = Erstellen nicht möglich ({$exists} bereits vorhanden, {$invalid} ungültig)
bulk-create-error-start = Geben Sie für Start eine Zahl ein
bulk-create-error-start-too-large = Start ist zu groß (die Zahlen würden überlaufen)
bulk-create-error-width = Geben Sie für Stellen 0–{$max} ein
bulk-create-error-count = Geben Sie für Anzahl 1–{$max} ein
toast-terminal-local-only = Ein Terminal kann nur in lokalen Ordnern geöffnet werden
toast-explorer-local-only = Der Datei-Explorer kann nur für lokale Ordner geöffnet werden
toast-eject-done = { $drive } kann jetzt sicher entfernt werden
toast-eject-in-use = { $drive } wird verwendet und kann nicht entfernt werden
toast-eject-in-use-by = { $drive } wird verwendet und kann nicht entfernt werden ({ $name })
toast-eject-not-removable = { $drive } ist kein Wechsellaufwerk
toast-eject-rejected = Windows hat das Entfernen von { $drive } verweigert
toast-eject-failed = { $drive } konnte nicht entfernt werden
toast-eject-busy = { $drive } wird bereits entfernt
toast-eject-no-drive = Der aktuelle Ort befindet sich nicht auf einem lokalen Laufwerk
toast-mount-done = { $path } als { $drive } bereitgestellt
toast-mount-in-use = { $drive } wird bereits verwendet
toast-mount-failed = Die Bereitstellung als { $drive } ist fehlgeschlagen
toast-mount-not-local = Nur ein lokaler Ordner kann als Laufwerk bereitgestellt werden
toast-unmount-done = Bereitstellung von { $drive } aufgehoben
toast-unmount-not-mounted = { $drive } ist nicht bereitgestellt
toast-unmount-not-subst = { $drive } wurde nicht durch Bereitstellen eines Ordners erstellt und kann hier nicht getrennt werden
toast-unmount-failed = Die Bereitstellung von { $drive } konnte nicht aufgehoben werden
toast-unmount-no-drive = Der aktuelle Ort befindet sich nicht auf einem Laufwerkbuchstaben
toast-map-network-drive-done = { $drive } mit { $path } verbunden
toast-map-network-drive-done-letter = Netzlaufwerk mit { $drive } verbunden
toast-map-network-drive-failed = Das Netzlaufwerk konnte nicht verbunden werden: { $reason }
toast-disconnect-network-drive-done = { $drive } getrennt ({ $path })
toast-disconnect-network-drive-not-connected = Das Netzlaufwerk ist bereits getrennt
toast-disconnect-network-drive-in-use = Das Netzlaufwerk wird verwendet und kann nicht getrennt werden
toast-disconnect-network-drive-busy = { $drive } wird bereits getrennt
toast-disconnect-network-drive-changed = { $drive } verweist jetzt auf eine andere Freigabe und wurde daher nicht getrennt
toast-disconnect-network-drive-failed = { $drive } konnte nicht getrennt werden (Fehler { $code })
toast-disconnect-not-network = { $drive } ist kein Netzlaufwerk
toast-disconnect-no-drive = Der aktuelle Ort befindet sich nicht auf einem Laufwerkbuchstaben
confirm-force-disconnect-title = Netzlaufwerk trennen
confirm-force-disconnect-body = { $drive } ({ $path }) hat geöffnete Dateien. Beim erzwungenen Trennen können nicht gespeicherte Änderungen verloren gehen. Trotzdem trennen?
mount-letter-menu-empty = Keine freien Laufwerkbuchstaben
toast-viewer-not-configured = Keine Betrachter-Anwendung registriert
toast-viewer-file-only = Nur Dateien können im Betrachter geöffnet werden
toast-viewer-local-only = Nur lokale Dateien können im Betrachter geöffnet werden
toast-viewer-no-rule-matched = Für diese Datei ist kein Betrachter registriert
toast-viewer-command-too-long = Die Befehlszeile ist zu lang, um den Betrachter zu starten
toast-open-rule-command-too-long = Die Befehlszeile ist zu lang, um die App für diese Datei zu starten
toast-edit-file-only = Nur Dateien können zum Bearbeiten geöffnet werden
toast-edit-local-only = Nur lokale Dateien können zum Bearbeiten geöffnet werden
toast-edit-too-long = Zu viele zum gleichzeitigen Öffnen. Wählen Sie weniger Dateien aus.
toast-edit-remote-multiple = Remotedateien einzeln bearbeiten
toast-edit-not-writable = Dateien, die nicht zurückgeladen werden können, können nicht bearbeitet werden
toast-remote-edit-started = „{ $name }“ wird bearbeitet. Bei jedem Speichern werden Sie zum Hochladen gefragt
toast-remote-open-read-only = Eine schreibgeschützte Kopie von „{ $name }“ geöffnet. Zum Bearbeiten und Zurückspeichern verwenden Sie Bearbeiten (E).
toast-remote-open-read-only-no-write-back = Eine schreibgeschützte Kopie von „{ $name }“ geöffnet. Änderungen können an diesem Ort nicht zurückgespeichert werden.
toast-remote-edit-kept = Nicht hochgeladene Änderungen beibehalten: { $path }
toast-diff-not-configured = Kein Vergleichstool festgelegt (Einstellungen > Vergleichstool)
toast-diff-too-many = Markieren Sie höchstens zwei Elemente zum Vergleichen
toast-diff-other-too-many = Markieren Sie höchstens ein Element im anderen Bereich
toast-diff-needs-two = Wählen Sie zwei Elemente zum Vergleichen aus
toast-diff-kind-mismatch = Eine Datei und ein Ordner können nicht verglichen werden
toast-diff-remote-folder = Nur lokale Ordner können verglichen werden
toast-diff-too-long = Die Befehlszeile ist zu lang
toast-diff-not-fetchable = Elemente von hier können nicht an das Vergleichstool übergeben werden
toast-user-command-not-configured = Kein externer Befehl registriert
toast-user-command-none-for-target = Kein externer Befehl passt zu den ausgewählten Elementen
toast-user-command-local-only = Nur lokale Elemente können an externe Befehle übergeben werden
toast-user-command-missing-value = Kein Ziel für { $macro_name } verfügbar
toast-user-command-failed = Der externe Befehl konnte nicht gestartet werden
toast-user-command-multi-valued-workdir = { $macro_name } im Arbeitsverzeichnis verweist auf mehr als ein Element
toast-user-command-unknown-alias = Der an diese Taste gebundene Benutzerbefehl existiert nicht mehr
toast-command-sequence-stopped = Die laufenden Schritte wurden angehalten
toast-command-sequence-failed = Angehalten: { $step } ist fehlgeschlagen
toast-command-sequence-cancelled = Angehalten: { $step } wurde abgebrochen
toast-command-sequence-after-dialog = Nach dem Dialog „{ $step }“ angehalten
toast-command-sequence-disabled = { $step } ist derzeit nicht verfügbar
user-commands-truncated = { $count } weitere nicht angezeigt
user-command-input-title = Eingabe für { $name }
open-with-truncated = { $count } weitere nicht angezeigt
mark-preset-truncated = { $count } weitere nicht angezeigt
filter-preset-today = Heute geändert
filter-preset-this-week = Diese Woche geändert (ab Montag)
filter-preset-this-month = Diesen Monat geändert
filter-preset-min-1mb = 1 MB oder größer
filter-preset-min-10mb = 10 MB oder größer
filter-preset-min-100mb = 100 MB oder größer
saved-filter-menu-empty = Keine gespeicherten Filter (unter Einstellungen > Filter > Voreinstellungen hinzufügen)
tab-rename-title = Name der Registerkarte (leer lassen, um den Ordnernamen zu verwenden)
tab-set-menu-empty = Keine gespeicherten Registerkartengruppen
tab-set-save-title = Registerkartengruppe speichern
tab-set-overwrite-confirm = „{ $name }“ überschreiben?
tab-set-delete-confirm = Registerkartengruppe „{ $name }“ löschen?
toast-tab-set-saved = Registerkartengruppe „{ $name }“ gespeichert
toast-tab-set-saved-excluded = { $count ->
    [one] { $count } Registerkarte übersprungen, „{ $name }“ gespeichert
   *[other] { $count } Registerkarten übersprungen, „{ $name }“ gespeichert
}
toast-tab-set-nothing-to-save = Keine Registerkarten können gespeichert werden (Cloud- und Suchergebnis-Registerkarten werden nicht gespeichert)
toast-tab-set-deleted = Registerkartengruppe „{ $name }“ gelöscht
toast-tab-set-save-failed = Die Registerkartengruppe konnte nicht gespeichert werden
toast-tab-set-limit = Sie können bis zu { $count } Registerkartengruppen speichern. Löschen Sie eine nicht mehr benötigte Gruppe, oder speichern Sie unter einem vorhandenen Namen
toast-preview-encoding-unavailable = Eine Textcodierung kann nur ausgewählt werden, solange Text angezeigt wird
toast-preview-load-full-unavailable = Weitere Inhalte können nur geladen werden, solange die Vorschau abgeschnittenen Text zeigt
toast-preview-load-full-limit = Diese Datei ist zu groß, um in der Vorschau weiter angezeigt zu werden
toast-preview-load-excluded-unavailable = Das Laden ist nur verfügbar, solange die Vorschau eine durch ein Ausschlussmuster zurückgehaltene Datei zeigt
toast-preview-window-open-failed = Die Vorschau konnte nicht in einem separaten Fenster geöffnet werden
toast-preview-image-unavailable = Drehen, Spiegeln und Zoomen funktionieren nur, solange ein Bild angezeigt wird
toast-preview-copy-image-failed = Das Bild konnte nicht in die Zwischenablage kopiert werden
toast-preview-image-copied = Bild kopiert
toast-preview-copy-text-unavailable = Text kann nur kopiert werden, solange die Vorschau Text zeigt
toast-preview-copy-text-no-selection = Nichts ausgewählt. Ziehen Sie, um Text auszuwählen, oder halten Sie beim Ziehen Alt gedrückt, um einen Block auszuwählen
toast-preview-copy-text-failed = Der Text konnte nicht in die Zwischenablage kopiert werden
toast-preview-advance-no-more = Keine weiteren Dateien in diesem Ordner
toast-preview-advance-unavailable = Zeigen Sie zuerst das Vorschaufenster an
toast-preview-slideshow-started = Diashow gestartet (alle { $seconds } s)
toast-preview-slideshow-stopped = Diashow beendet
toast-preview-slideshow-ended = Diashow beendet
toast-archive-encoding-no-target = Wählen Sie ein Archiv aus, oder führen Sie dies in einem Archiv aus
toast-archive-encoding-unsupported = Dieses Format speichert die Codierung seiner Dateinamen
toast-archive-encoding-applied = Dateinamen im Archiv werden jetzt als { $encoding } gelesen
toast-archive-password-no-target = Wählen Sie ein Archiv aus, oder führen Sie dies in einem Archiv aus
toast-archive-password-unsupported = Dieses Format unterstützt kein Kennwort
toast-archive-password-not-keyable = Der Archivname ist für ein Kennwort zu ungewöhnlich
toast-archive-password-stored = Kennwort für „{ $name }“ für diese Sitzung gespeichert
toast-pane-sync-needs-dual = Die Bereichssynchronisierung erfordert die Zweibereichsansicht
toast-nav-sync-on = Navigationssynchronisierung ein
toast-nav-sync-off = Navigationssynchronisierung aus
toast-nav-sync-needs-dual = Die Navigationssynchronisierung erfordert die Zweibereichsansicht
toast-nav-sync-unreachable = Der andere Bereich ist nicht gefolgt: kein passender Ort
toast-nav-sync-missing = Der andere Bereich ist nicht gefolgt: Ordner nicht gefunden
toast-nav-sync-locked = Der andere Bereich ist nicht gefolgt: Seine Registerkarte ist gesperrt
toast-device-wait = Warten auf {$name}. Ein gesperrtes Gerät kann nicht gelesen werden. Wenn es gesperrt ist, entsperren Sie es
toast-tree-lock-on = Baumansicht gesperrt (Enter öffnet den Ordner)
toast-tree-lock-off = Baumansicht entsperrt
toast-pane-swap-needs-dual = Das Tauschen der Bereiche erfordert die Zweibereichsansicht
toast-pane-focus-needs-dual = Das Wechseln zwischen Bereichen erfordert die Zweibereichsansicht
toast-compare-needs-dual = Der Ordnervergleich erfordert die Zweibereichsansicht
toast-compare-synthetic-view = Nur echte Ordner können verglichen werden
toast-compare-marked = { $count ->
    [one] { $count } übereinstimmendes Element markiert
   *[other] { $count } übereinstimmende Elemente markiert
}
toast-compare-unreadable = { $count ->
    [one] { $count } Datei konnte für den Inhaltsvergleich nicht gelesen werden
   *[other] { $count } Dateien konnten für den Inhaltsvergleich nicht gelesen werden
}
toast-compare-view-changed = Die Ansicht hat sich während des Vergleichs geändert, daher wurde nichts markiert
toast-compare-cancelled = Der Inhaltsvergleich wurde abgebrochen, daher wurde nichts markiert
menu-file-new-window = Neues Fenster(&N)
menu-file-exit = Beenden(&X)
menu-file-open = Öffnen(&O)
menu-open-in-new-tab = In neuer Registerkarte öffnen(&N)
menu-open-in-other-pane = Im anderen Bereich öffnen(&H)
menu-tab-new = Neue Registerkarte(&T)
menu-tab-duplicate = Registerkarte duplizieren(&D)
menu-tab-move-to-other-pane = Registerkarte in anderen Bereich verschieben(&M)
menu-tab-copy-to-other-pane = Registerkarte in anderen Bereich kopieren(&Y)
menu-tab-toggle-lock = Registerkarte sperren(&K)
menu-tab-rename = Registerkarte umbenennen…(&N)
menu-tab-color = Registerkartenfarbe(&V)
menu-tab-color-none = Keine(&N)
menu-tab-close = Registerkarte schließen(&C)
menu-tab-close-others = Andere Registerkarten schließen(&O)
menu-tab-close-left = Registerkarten links schließen(&L)
menu-tab-close-right = Registerkarten rechts schließen(&R)
menu-tab-reopen-closed = Geschlossene Registerkarte erneut öffnen(&U)
menu-tab-set-save = Registerkartengruppe speichern…(&S)
menu-tab-set-open = Registerkartengruppe öffnen…(&P)
menu-file-properties = Attribute ändern(&A)
menu-create-shortcut = Verknüpfung erstellen(&S)
menu-create-link = Link erstellen(&L)
menu-bulk-create = Mehrere Dateien erstellen(&B)...
menu-shell-more = Mehr(&W)
menu-dir = Verzeichnis(&D)
menu-dir-new = Neu(&N)
menu-dir-new-with-selection = Auswahl in neuen Ordner verschieben(&M)
menu-new-submenu = Neu(&N)
menu-new-folder-item = Ordner(&F)
menu-new-file-item = Leere Datei(&E)
menu-edit = Bearbeiten(&E)
menu-edit-copy = Kopieren(&C)
menu-edit-move = Verschieben(&M)
menu-edit-delete = Löschen(&D)
menu-edit-delete-permanent = Endgültig löschen(&E)
menu-edit-rename = Umbenennen(&R)
menu-batch-rename = Mehrfachumbenennung(&A)...
menu-clipboard-copy = In Zwischenablage kopieren(&K)
menu-clipboard-cut = In Zwischenablage ausschneiden(&T)
menu-copy-path-submenu = Pfad kopieren(&P)
menu-mark-submenu = Auswählen und Markieren(&S)
menu-recycle-bin-submenu = Papierkorb(&N)
menu-layout-submenu = Layout(&L)
menu-preview-submenu = Vorschau und Details(&P)
menu-icon-size-submenu = Symbolgröße(&Z)
menu-filter-submenu = Filter(&F)
menu-archive-submenu = Archiv(&C)
menu-analysis-submenu = Ordneranalyse(&F)
menu-verify-submenu = Überprüfung(&V)
menu-modify-files-submenu = Dateien bearbeiten(&M)
menu-drives-submenu = Laufwerke(&D)
menu-copy-path = Vollständigen Pfad kopieren(&P)
menu-copy-name = Namen kopieren(&N)
menu-copy-parent-path = Ordnerpfad kopieren(&F)
menu-copy-path-quoted = Vollständigen Pfad in Anführungszeichen kopieren(&Q)
menu-copy-path-forward-slash = Mit Schrägstrichen kopieren(&S)
menu-copy-path-double-backslash = Mit doppelten Backslashes kopieren(&B)
menu-copy-path-extended = Langpfadform kopieren(&L)
menu-copy-path-short = 8.3-Kurzform kopieren(&8)
menu-copy-dir-tree = Ordnerstruktur kopieren (relativ)(&D)
menu-clipboard-paste = Aus Zwischenablage einfügen(&V)
menu-paste-into-folder = In ausgewählten Ordner einfügen(&J)
menu-clipboard-paste-history = Aus Zwischenablageverlauf einfügen(&9)...
menu-lift-contents = Ordnerinhalt hochziehen(&L)
menu-edit-restore = Wiederherstellen(&U)
menu-edit-restore-all = Alle wiederherstellen(&L)
menu-edit-empty-recycle-bin = Papierkorb leeren(&S)
menu-go-recycle-bin = Papierkorb öffnen(&T)
menu-go-virtual-trash = Virtuellen Papierkorb öffnen(&V)...
menu-edit-undo = Rückgängig(&Z)
menu-edit-redo = Wiederholen(&Y)
menu-edit-undo-history = Rückgängig-Verlauf(&8)...
menu-edit-select-all = Alle auswählen(&A)
menu-mark-pattern = Nach Muster markieren(&G)...
menu-mark-pattern-preset = Nach Voreinstellung markieren(&Q)...
menu-mark-pattern-toggle = Letzte Mustermarkierung umschalten(&O)
menu-mark-invert = Markierungen umkehren(&I)
menu-mark-restore = Markierungen wiederherstellen(&X)
menu-mark-to-end = Vom Cursor bis zum Ende markieren(&1)
menu-mark-to-start = Vom Anfang bis zum Cursor markieren(&2)
menu-mark-range-from-last = Bereich ab letzter Markierung markieren(&3)
menu-mark-same-extension = Gleiche Erweiterung markieren(&4)
menu-mark-same-basename = Gleichen Basisnamen markieren(&5)
menu-mark-copy-to-other = Markierungen in anderen Bereich kopieren(&6)
menu-mark-copy-from-other = Markierungen aus anderem Bereich kopieren(&7)
menu-compare-mark = Nach Ordnervergleich markieren(&W)...
menu-folder-sync = Ordner synchronisieren(&H)...
menu-view = Ansicht(&V)
menu-view-refresh = Aktualisieren(&R)
menu-view-auto-update = Automatische Aktualisierung anhalten(&A)
menu-view-nav-sync = Navigationssynchronisierung(&2)
menu-view-single-pane = Einzelbereichsansicht(&I)
menu-view-dual-pane = Zweibereichsansicht(&E)
menu-view-tree = Ordnerbaum(&T)
menu-tree-reveal-current = Bis zum aktuellen Ordner erweitern(&E)
menu-tree-collapse-all = Alle reduzieren(&C)
menu-tree-collapse-others = Alle außer dem aktuellen Ordner reduzieren(&O)
menu-tree-filter = Baumansicht filtern(&F)
menu-tree-lock = Baumansicht sperren(&5)
menu-view-toolbar = Symbolleiste(&O)
menu-view-status-bar = Statusleiste(&B)
menu-view-folder-bar = Ordnerleiste(&6)
menu-view-grid = Rasteransicht(&G)
menu-view-icon-size-medium = Mittelgroße Symbole(&M)
menu-view-icon-size-large = Große Symbole(&L)
menu-view-icon-size-extra-large = Sehr große Symbole(&X)
menu-view-sort-menu = Sortieren nach(&V)...
menu-view-group-menu = Gruppieren nach(&U)...
menu-view-show-hidden = Ausgeblendete Dateien anzeigen(&H)
menu-view-flatten-subfolders = Unterordner einbeziehen(&J)
menu-view-suspend-global-hide = Muster für immer ausgeblendete Elemente aussetzen(&N)
menu-filter-preset = Nach Voreinstellung filtern(&Q)...
menu-toggle-held-filter = Filter beibehalten(&K)
menu-toggle-held-filter-scope = Beibehaltenen Filter auf Vorgänge anwenden(&F)
menu-view-col-autofit = Spaltenbreite anpassen(&F)
menu-view-col-autofit-all = Alle Spaltenbreiten anpassen(&A)
menu-view-preview = Vorschaufenster(&P)
menu-view-info-pane = Detailbereich(&1)
menu-view-preview-window = Vorschau in separatem Fenster anzeigen(&3)
menu-view-preview-window-topmost = Vorschaufenster im Vordergrund halten(&4)
menu-preview-encoding = Mit Zeichencodierung erneut öffnen(&C)…
menu-preview-load-full = Gesamten Text laden(&W)
menu-preview-load-excluded = Diese Datei laden(&L)
menu-preview-rotate-left = Um 90° nach links drehen(&L)
menu-preview-rotate-right = Um 90° nach rechts drehen(&R)
menu-preview-flip-horizontal = Horizontal spiegeln(&H)
menu-preview-flip-vertical = Vertikal spiegeln(&V)
menu-preview-zoom-actual = Originalgröße(&A)
menu-preview-zoom-fit = An Fenster anpassen(&F)
menu-preview-copy-image = Bild kopieren(&C)
menu-preview-copy-text = Auswahl kopieren(&Y)
menu-preview-prev = Vorherige Datei(&P)
menu-preview-next = Nächste Datei(&N)
menu-preview-slideshow = Diashow(&S)
menu-archive-encoding = Zeichencodierung der Archivdateinamen(&Z)…
menu-archive-password = Archivkennwort eingeben(&Y)…
menu-view-refresh-context = Aktualisieren(&E)
menu-tools = Extras(&T)
menu-find-empty-folders = Leere Ordner suchen(&E)
menu-folder-size = Ordnergröße berechnen(&Z)
menu-folder-size-on-disk = Belegung auf dem Datenträger berechnen(&O)
menu-file-type-summary = Dateityp-Übersicht(&Y)...
menu-export-list = Dateiliste exportieren(&L)...
menu-file-verify = Dateien überprüfen(&V)...
menu-create-checksum = Prüfsummendatei erstellen(&H)...
menu-verify-checksum = Mit Prüfsummendatei überprüfen(&F)...
menu-convert-text = Textcodierung / Zeilenenden konvertieren(&P)...
menu-rotate-image-left = Bilddatei nach links drehen(&5)
menu-rotate-image-right = Bilddatei nach rechts drehen(&6)
menu-sort-similar = In ähnliche Ordner sortieren(&1)...
menu-compare-files = Mit Vergleichstool vergleichen(&C)
menu-find-duplicates = Doppelte Dateien suchen(&D)...
menu-open-terminal = Terminal hier öffnen(&T)
menu-open-terminal-admin = Terminal hier als Administrator öffnen(&A)
menu-open-in-explorer = Im Datei-Explorer öffnen(&X)
menu-eject-drive = Laufwerk sicher entfernen(&R)
menu-mount-as-drive = Als Laufwerkbuchstabe bereitstellen(&M)...
menu-mount-as-drive-submenu = Als Laufwerkbuchstabe bereitstellen(&Y)
menu-unmount-drive = Bereitstellung des Laufwerks aufheben(&W)
menu-map-network-drive = Netzlaufwerk verbinden(&K)...
menu-disconnect-network-drive = Netzlaufwerk trennen(&G)
menu-file-extract = Extrahieren(&U)...
menu-file-split = Datei teilen(&S)...
menu-file-join = Dateien zusammenfügen(&J)...
menu-file-unblock = Entsperren(&I)
menu-user-commands = Benutzerbefehle(&U)...
menu-notifications = Benachrichtigungsverlauf(&N)...
menu-job-list = Auftragsliste(&B)...
menu-operation-log = Vorgangsprotokoll(&Q)...
menu-settings = Einstellungen(&S)
menu-settings-open = Einstellungen öffnen(&O)...
menu-settings-export = Einstellungen exportieren(&E)...
menu-settings-import = Einstellungen importieren(&I)...
menu-help = Hilfe(&H)
menu-help-shortcuts = Tastenkombinationen(&K)
menu-help-about = Info(&A)
status-processing = Verarbeitung... ({$count})
status-key-prefix-pending = { $keys } — warte auf die nächste Taste (Esc zum Abbrechen)
status-preparing = Vorbereitung...
status-items = { $count ->
    [one] {$count} Element
   *[other] {$count} Elemente
}
status-auto-update-paused = Automatische Aktualisierung angehalten
status-nav-sync = Synchronisiert
status-tree-locked = Baumansicht gesperrt
status-items-filtered = { $total ->
    [one] {$visible} / {$total} Element
   *[other] {$visible} / {$total} Elemente
}
status-held-filter = Beibehalten: {$query}
status-held-filter-scoped = Beibehalten: {$query} (gilt für Vorgänge)
status-selection = {$count} ausgewählt ({$size})
status-selection-simple = {$count} ausgewählt
status-folder-size = Ordnergröße {$size}
status-folder-size-partial = Ordnergröße {$size} (teilweise nicht lesbar)
status-folder-size-computing = Ordnergröße wird berechnet... {$size}
status-folder-size-masked = Ordnergröße {$size} (Maske {$mask})
status-folder-size-masked-partial = Ordnergröße {$size} (Maske {$mask}, teilweise nicht lesbar)
status-folder-size-masked-computing = Ordnergröße wird berechnet... {$size} (Maske {$mask})
folder-size-with-allocated = {$size} ({$allocated} auf dem Datenträger)
folder-size-with-allocated-dedup = { $links ->
    [one] {$size} ({$allocated} auf dem Datenträger, {$links} doppelter Hardlink ausgeschlossen)
   *[other] {$size} ({$allocated} auf dem Datenträger, {$links} doppelte Hardlinks ausgeschlossen)
}
status-disk = Frei: {$free} / {$total}
drive-bar-tooltip = {$drive}  —  {$capacity}
drive-bar-tooltip-fs = {$drive}  —  {$fs}  —  {$capacity}
omnibar-filter-placeholder = Filter (z. B. *.jpg size:>1MB m/…/)
omnibar-tree-filter-placeholder = Baumansicht filtern (z. B. proj *.d m/…/)
omnibar-command-placeholder = Befehl
omnibar-search-placeholder = Suche
omnibar-mark-placeholder = Muster zum Markieren (*.txt, -D, m/…/, size:>1MB funktionieren ebenfalls)
omnibar-tabs-placeholder = Registerkarte
omnibar-tabs-pane-left = Links
omnibar-tabs-pane-right = Rechts
omnibar-tabs-closed = Geschlossen
omnibar-go-placeholder = Zu Ort wechseln (Lesezeichen, Angeheftet, Laufwerke, Standardordner, Verlauf)
omnibar-go-group-registered = Lesezeichen
omnibar-go-group-pinned = Angeheftet
omnibar-go-group-drive = Laufwerk
omnibar-go-group-builtin = Ordner
omnibar-go-group-history = Verlauf
address-scheme-sftp = SSH-Dateiübertragung
address-scheme-ftp = FTP (unverschlüsselt)
address-scheme-ftps = FTP über TLS
address-scheme-webdav = WebDAV (unverschlüsseltes HTTP)
address-scheme-davs = WebDAV (HTTPS)
address-scheme-s3 = Amazon S3 / S3-kompatibel (HTTPS)
address-scheme-s3http = S3-kompatibel (unverschlüsseltes HTTP)
address-scheme-seafile = Seafile (HTTPS)
address-scheme-seafilehttp = Seafile (unverschlüsseltes HTTP)
address-scheme-mega = MEGA
toast-mark-pattern-missing = Es wurde kein Muster zum Markieren angegeben
toast-mark-preset-none = Es sind keine Voreinstellungen registriert
toast-mark-restore-none = Keine Markierungen zum Wiederherstellen
toast-mark-range-no-anchor = Markierung für den Bereichsanfang nicht gefunden
toast-mark-similar-no-cursor = Kein Element unter dem Cursor
toast-isearch-mark-none = Keine passenden Elemente
toast-isearch-no-marks = Keine markierten Elemente
toast-key-sequence-undefined = { $keys } ist keiner Aktion zugewiesen
toast-mark-copy-needs-dual = Das Kopieren von Markierungen erfordert die Zweibereichsansicht
toast-mark-copy-synthetic-view = Nur echte Ordner können Markierungen teilen
toast-mark-copy-none = Keine Markierungen zum Kopieren
toast-mark-copy-marked = { $count ->
    [one] { $count } Element markiert
   *[other] { $count } Elemente markiert
}
toast-mark-pattern-unreadable-token = Der Wert kann nicht gelesen werden: { $tokens }
toast-mark-pattern-unsupported-token = Kann nicht zum Markieren verwendet werden: { $tokens }
toast-mark-pattern-awaiting-metadata = Metadaten werden vor dem Markieren gelesen…
toast-name-pattern-unterminated-regex = Schließen Sie den regulären Ausdruck mit m/…/ ab
toast-name-pattern-empty-regex = Der reguläre Ausdruck ist leer
toast-name-pattern-invalid-regex = Ungültiger regulärer Ausdruck: {$reason}
breadcrumb-flyout-empty = Keine Unterordner
breadcrumb-flyout-truncated = {$count} weitere nicht angezeigt
cascade-dest-here = Dieser Ordner
cascade-dest-loading = Wird geladen…
cascade-dest-error = Die Unterordner konnten nicht gelesen werden
nav-history-truncated = {$count} weitere nicht angezeigt
clipboard-history-items = { $others ->
    [0] {$name}
   *[other] {$name} und {$others} weitere
}
clipboard-history-kind-copy = Kopieren
clipboard-history-kind-cut = Ausschneiden
clipboard-history-row = {$time}  {$items} ({$kind})
clipboard-history-empty = Kein Zwischenablageverlauf
search-result-name = Suche: {$term}
flatten-result-name = Mit Unterordnern: {$name}
tag-view-name = Tag: {$name}
tag-temporary-default-name = Arbeitssatz { $n }
tag-temporary-label = { $name } (temporär)
error-transfer-into-view = In Suchergebnisse oder Tag-Ansichten können keine Elemente kopiert oder verschoben werden
error-dest-root-relative-no-drive = Ein Ziel, das mit \ beginnt, wird auf dem Laufwerk des Ordners angelegt, von dem aus dieser Dialog gestartet wurde, aber dieser Ordner liegt nicht auf einem Laufwerk. Geben Sie den vollständigen Pfad ein, zum Beispiel C:\Ordner.
error-dest-relative-no-folder = Ein als Name eingegebenes Ziel wird in dem Ordner angelegt, von dem aus dieser Dialog gestartet wurde, aber dieser Ort ist kein Ordner auf einem Laufwerk. Geben Sie den vollständigen Pfad ein, zum Beispiel C:\Ordner.
error-dest-drive-relative = Ein Ziel wie D:Ordner, ohne \ nach dem Laufwerksbuchstaben, wird nicht unterstützt. Geben Sie stattdessen D:\Ordner ein.
error-root-not-transferable = Laufwerke und Stammverzeichnisse von Cloud-Diensten können nicht kopiert oder verschoben werden
error-root-not-deletable = Laufwerke und Stammverzeichnisse von Cloud-Diensten können nicht gelöscht werden
error-synced-root-not-deletable = Synchronisierte Ordner können hier nicht gelöscht werden. Um den Ordner selbst zu löschen, öffnen Sie ihn an seinem tatsächlichen Speicherort.
error-synced-root-not-movable = Synchronisierte Ordner können hier nicht verschoben werden (Kopieren ist möglich). Um den Ordner selbst zu verschieben, öffnen Sie ihn an seinem tatsächlichen Speicherort.
error-source-fs-unavailable = Der Quellort konnte nicht geöffnet werden. Überprüfen Sie die Verbindung oder den Anmeldestatus
error-source-rows-unresolvable = { $count ->
    [one] Der Ort von „{$name}“ konnte nicht geöffnet werden ({$count} nicht auflösbares Element). Überprüfen Sie die Verbindung oder den Anmeldestatus
   *[other] Der Ort von „{$name}“ konnte nicht geöffnet werden ({$count} nicht auflösbare Elemente). Überprüfen Sie die Verbindung oder den Anmeldestatus
}
error-source-recycle-bin-items = Elemente im Papierkorb können für diesen Vorgang nicht verwendet werden. Stellen Sie sie zuerst wieder her
error-source-rows-not-filesystem = { $count ->
    [one] „{$name}“ ist kein Dateisystemort und kann nicht verwendet werden ({$count} Element)
   *[other] „{$name}“ ist kein Dateisystemort und kann nicht verwendet werden ({$count} Elemente)
}
error-transfer-as-single-only = „Kopieren als“ und „Verschieben als“ funktionieren nur mit genau einem ausgewählten Element
error-filtered-transfer-no-match = Kein ausgewähltes Element entspricht dem gespeicherten Filter
error-filtered-transfer-unreadable-token = Dieser gespeicherte Filter enthält eine Bedingung, deren Wert nicht gelesen werden kann: { $tokens }. Beheben Sie dies unter Einstellungen > Filter > Voreinstellungen und versuchen Sie es erneut
error-filtered-transfer-no-condition = Dieser gespeicherte Filter enthält keine Bedingung, die das Ziel eingrenzt
error-filtered-transfer-unsupported-token = Dieser gespeicherte Filter verwendet { $tokens }, was sich nicht zum Eingrenzen dieses Vorgangs eignet. Entfernen Sie es aus der Bedingung und versuchen Sie es erneut
error-exclude-pattern-path = Dieses Muster darf kein Pfadtrennzeichen enthalten (nur einen Namen verwenden): { $pattern }
error-excluded-transfer-all-excluded = Alle ausgewählten Elemente entsprechen dem Ausschlussmuster, daher wurde nichts übertragen
error-filtered-delete-unsupported-location = Gefiltertes Löschen ist im Papierkorb oder in der Liste der angehefteten Elemente nicht verfügbar
error-lift-folders-only = „Ordnerinhalt hochziehen“ funktioniert nur mit Ordnern
error-lift-scattered = Elemente aus verschiedenen Ordnern können nicht gemeinsam hochgezogen werden
confirm-transfer-copy-title = Kopieren bestätigen
confirm-transfer-move-title = Verschieben bestätigen
confirm-transfer-copy-one = „{ $name }“ nach „{ $dest }“ kopieren?
confirm-transfer-move-one = „{ $name }“ nach „{ $dest }“ verschieben?
confirm-transfer-copy = { $count ->
    [one] { $count } Element nach „{ $dest }“ kopieren?
   *[other] { $count } Elemente nach „{ $dest }“ kopieren?
}
confirm-transfer-move = { $count ->
    [one] { $count } Element nach „{ $dest }“ verschieben?
   *[other] { $count } Elemente nach „{ $dest }“ verschieben?
}
confirm-transfer-mask-note = In Ordnern werden nur Dateien einbezogen, die der Maske „{$mask}“ entsprechen. Nicht passende Dateien und Ordner ohne passende Dateien werden nicht übertragen.
confirm-lift-title = Hochziehen bestätigen
confirm-lift-one = Den Inhalt von „{ $name }“ nach „{ $dest }“ verschieben und den geleerten Ordner löschen?
confirm-lift = { $count ->
    [one] Den Inhalt von { $count } Ordner nach „{ $dest }“ verschieben und den geleerten Ordner löschen?
   *[other] Den Inhalt von { $count } Ordnern nach „{ $dest }“ verschieben und die geleerten Ordner löschen?
}
confirm-duplicate-title = Duplizieren bestätigen
confirm-duplicate = { $count ->
    [one] { $count } Element duplizieren?
   *[other] { $count } Elemente duplizieren?
}
cmd-file-open = Öffnen
cmd-file-properties = Attribute ändern
cmd-file-new-window = Neues Fenster
cmd-file-exit = Beenden
cmd-edit-copy = Kopieren
cmd-edit-move = Verschieben
cmd-edit-copy-keep-folders = Kopieren mit Ordnerstruktur
cmd-edit-move-keep-folders = Verschieben mit Ordnerstruktur
cmd-edit-copy-flatten = Kopieren ohne Ordnerstruktur
cmd-edit-move-flatten = Verschieben ohne Ordnerstruktur
cmd-edit-copy-as = Kopieren als
cmd-edit-move-as = Verschieben als
cmd-edit-copy-filtered = Gefiltert kopieren
cmd-edit-move-filtered = Gefiltert verschieben
cmd-edit-copy-excluding = Kopieren mit Ausschlussmustern
cmd-edit-move-excluding = Verschieben mit Ausschlussmustern
cmd-edit-delete-filtered = Mit gespeichertem Filter löschen
cmd-edit-lift-contents = Ordnerinhalt hochziehen
cmd-clipboard-copy = In die Zwischenablage kopieren
cmd-clipboard-cut = In die Zwischenablage ausschneiden
cmd-copy-path = Vollständigen Pfad kopieren
cmd-copy-name = Namen kopieren
cmd-copy-parent-path = Ordnerpfad kopieren
cmd-copy-path-quoted = Vollständigen Pfad in Anführungszeichen kopieren
cmd-copy-path-forward-slash = Mit Schrägstrichen kopieren
cmd-copy-path-double-backslash = Mit doppelten Backslashes kopieren
cmd-copy-path-extended = Langpfadform kopieren
cmd-copy-path-short = 8.3-Kurzform kopieren
cmd-copy-dir-tree = Ordnerstruktur kopieren (relative Pfade)
cmd-clipboard-paste = Aus der Zwischenablage einfügen
cmd-paste-into-folder = In ausgewählten Ordner einfügen
cmd-clipboard-paste-history = Aus dem Zwischenablageverlauf einfügen
cmd-edit-delete = Löschen
cmd-edit-delete-permanent = Endgültig löschen
cmd-edit-rename = Umbenennen
cmd-batch-rename = Mehrfachumbenennung
cmd-create-shortcut = Verknüpfung erstellen
cmd-bulk-create = Mehrere Dateien erstellen
cmd-create-link = Link erstellen
cmd-edit-restore = Wiederherstellen
cmd-edit-restore-all = Alle wiederherstellen
cmd-edit-empty-recycle-bin = Papierkorb leeren
cmd-go-recycle-bin = Papierkorb öffnen
cmd-go-virtual-trash = Virtuellen Papierkorb öffnen
cmd-edit-undo = Rückgängig
cmd-edit-redo = Wiederholen
cmd-edit-undo-history = Rückgängig-Verlauf
cmd-dir-new = Neuer Ordner
cmd-dir-new-with-selection = Auswahl in neuen Ordner verschieben
cmd-register-folder = Lesezeichen umschalten
cmd-show-registered-folders = Lesezeichen
cmd-file-new = Neue Datei
cmd-file-edit = Bearbeiten
cmd-file-info = Eigenschaften
cmd-file-duplicate = Duplizieren
cmd-file-execute = Ausführen
cmd-file-view = Im Betrachter öffnen
cmd-file-compress = Komprimieren
cmd-file-extract = Extrahieren
cmd-file-split = Datei teilen
cmd-file-join = Dateien zusammenfügen
cmd-file-timestamp = Zeitstempel ändern
cmd-file-unblock = Entsperren
cmd-pin-folder = Angehefteten Ordner umschalten
cmd-transfer-registered-copy = In Lesezeichen-Ordner kopieren
cmd-transfer-registered-move = In Lesezeichen-Ordner verschieben
cmd-transfer-cascade-copy = In Ordner unter einem Lesezeichen kopieren
cmd-transfer-cascade-move = In Ordner unter einem Lesezeichen verschieben
cmd-view-refresh = Aktualisieren
cmd-view-auto-update = Automatische Aktualisierung anhalten
cmd-view-nav-sync = Navigationssynchronisierung (Bereiche folgen einander)
cmd-view-tree = Baumansicht umschalten
cmd-tree-reveal-current = Baumansicht bis zum aktuellen Ordner erweitern
cmd-tree-collapse-all = Alle Knoten der Baumansicht reduzieren
cmd-tree-collapse-others = Baumansicht außer aktuellem Ordner reduzieren
cmd-tree-filter = Baumansicht filtern
cmd-tree-lock = Baumansicht sperren (Auswählen öffnet den Ordner nicht)
cmd-view-toolbar = Symbolleiste umschalten
cmd-view-status-bar = Statusleiste umschalten
cmd-view-folder-bar = Ordnerleiste umschalten
cmd-view-grid = Raster-/Detailansicht umschalten
cmd-view-icon-size-medium = Mittelgroße Symbole (96 px)
cmd-view-icon-size-large = Große Symbole (144 px)
cmd-view-icon-size-extra-large = Sehr große Symbole (192 px)
cmd-view-sort-name = Nach Name sortieren
cmd-view-sort-size = Nach Größe sortieren
cmd-view-sort-modified = Nach Änderungsdatum sortieren
cmd-view-sort-created = Nach Erstellungsdatum sortieren
cmd-view-sort-type = Nach Typ sortieren
cmd-view-sort-date-taken = Nach Aufnahmedatum sortieren
cmd-view-sort-dimensions = Nach Abmessungen sortieren
cmd-view-sort-title = Nach Titel sortieren
cmd-view-sort-artist = Nach Interpret sortieren
cmd-view-sort-album = Nach Album sortieren
cmd-view-sort-pages = Nach Seitenzahl sortieren
cmd-view-sort-ascending = Aufsteigend sortieren
cmd-view-sort-descending = Absteigend sortieren
cmd-view-sort-next-role = Nächster Sortierschlüssel
cmd-view-sort-prev-role = Vorheriger Sortierschlüssel
cmd-view-sort-menu = Sortierreihenfolge wählen
cmd-view-group-menu = Gruppierung wählen
cmd-view-sort-then-name = Dann nach Name sortieren
cmd-view-sort-then-size = Dann nach Größe sortieren
cmd-view-sort-then-modified = Dann nach Änderungsdatum sortieren
cmd-view-sort-then-created = Dann nach Erstellungsdatum sortieren
cmd-view-sort-then-type = Dann nach Typ sortieren
cmd-view-sort-then-date-taken = Dann nach Aufnahmedatum sortieren
cmd-view-sort-then-dimensions = Dann nach Abmessungen sortieren
cmd-view-sort-then-title = Dann nach Titel sortieren
cmd-view-sort-then-artist = Dann nach Interpret sortieren
cmd-view-sort-then-album = Dann nach Album sortieren
cmd-view-sort-then-pages = Dann nach Seitenzahl sortieren
cmd-view-sort-clear-secondary = Sekundäre Sortierschlüssel löschen
sort-menu-then = Dann sortieren nach
sort-menu-metadata = Metadaten
cmd-view-group-none = Keine Gruppierung
cmd-view-group-name = Nach Name gruppieren
cmd-view-group-type = Nach Typ gruppieren
cmd-view-group-modified = Nach Änderungsdatum gruppieren
cmd-view-group-created = Nach Erstellungsdatum gruppieren
cmd-view-group-size = Nach Größe gruppieren
cmd-view-group-date-taken = Nach Aufnahmedatum gruppieren
cmd-view-group-dimensions = Nach Abmessungen gruppieren
cmd-view-group-title = Nach Titel gruppieren
cmd-view-group-artist = Nach Interpret gruppieren
cmd-view-group-album = Nach Album gruppieren
cmd-view-group-pages = Nach Seiten gruppieren
cmd-view-show-hidden = Ausgeblendete Dateien umschalten
cmd-view-flatten-subfolders = Unterordner einbeziehen
cmd-view-suspend-global-hide = Muster für immer ausgeblendete Elemente aussetzen
cmd-filter-preset = Nach Voreinstellung filtern
cmd-toggle-held-filter = Beibehaltenen Filter umschalten
cmd-toggle-held-filter-scope = Anwenden des beibehaltenen Filters auf Vorgänge umschalten
cmd-view-preview = Vorschaufenster umschalten
cmd-view-info-pane = Detailbereich umschalten
cmd-view-preview-window = Vorschau in separatem Fenster umschalten
cmd-view-preview-window-topmost = Vorschaufenster immer im Vordergrund umschalten
cmd-view-switch-side-pane-tab = Registerkarte des Seitenbereichs wechseln (Details / Vorschau)
cmd-preview-encoding = Textcodierung der Vorschau wählen
cmd-preview-load-full = Gesamten Vorschautext laden
cmd-preview-load-excluded = Ausgeschlossene Datei in die Vorschau laden
cmd-preview-rotate-left = Vorschaubild nach links drehen
cmd-preview-rotate-right = Vorschaubild nach rechts drehen
cmd-preview-flip-horizontal = Vorschaubild horizontal spiegeln
cmd-preview-flip-vertical = Vorschaubild vertikal spiegeln
cmd-preview-zoom-actual = Vorschaubild in Originalgröße anzeigen
cmd-preview-zoom-fit = Vorschaubild an den Bereich anpassen
cmd-preview-copy-image = Vorschaubild kopieren
cmd-preview-copy-text = Auswahl der Vorschau kopieren
cmd-preview-next = Nächste Datei in der Vorschau anzeigen
cmd-preview-prev = Vorherige Datei in der Vorschau anzeigen
cmd-preview-slideshow = Diashow starten oder beenden
cmd-archive-encoding = Zeichencodierung der Archivdateinamen wählen
cmd-archive-password = Archivkennwort eingeben
cmd-view-reset-props = Ansichtseinstellungen für diesen Ordner zurücksetzen
placeholder-loading = Wird geladen…
placeholder-empty-folder = Dieser Ordner ist leer
placeholder-no-filter-match = Keine Elemente entsprechen dem Filter
placeholder-filter-awaiting-metadata = Metadaten werden gelesen…
placeholder-no-search-results = Keine Elemente entsprechen Ihrer Suche
placeholder-no-device-storage = Auf dem Gerät wurde kein Speicher gefunden. Wenn das Gerät gesperrt ist, entsperren Sie es; wenn es fragt, wofür USB verwendet werden soll, wählen Sie „Dateiübertragung“. Laden Sie dann mit „Aktualisieren“ (standardmäßig F5) neu
placeholder-no-network-hosts = Im Netzwerk wurden keine Computer gefunden. Die Netzwerkerkennung ist möglicherweise ausgeschaltet. Geben Sie \\servername in die Adressleiste ein, um einen Server direkt zu öffnen
placeholder-listing-error = Dieser Ordner konnte nicht aufgelistet werden: { $reason }
preview-loading = Wird geladen…
preview-excluded = Diese Datei entspricht einem Ausschlussmuster und wird daher nicht automatisch geladen. Klicken Sie mit der rechten Maustaste und wählen Sie „Diese Datei laden“, um sie anzuzeigen.
preview-truncated = …(abgeschnitten — klicken Sie mit der rechten Maustaste und wählen Sie „Gesamten Text laden“, um den Rest anzuzeigen)
preview-truncated-full = …(abgeschnitten — diese Datei ist zu groß, um in der Vorschau weiter angezeigt zu werden; öffnen Sie sie im Betrachter (V), um den gesamten Text zu sehen)
preview-meta-unsupported = Dieses Format kann nicht in der Vorschau angezeigt werden
preview-meta-too-large = Die Datei ist zu groß für die Vorschau
preview-meta-failed = Die Vorschau konnte nicht erstellt werden
preview-meta-handler-unresponsive = Das Programm für die Vorschau dieses Dateityps reagiert nicht mehr, daher wurde die Vorschau abgebrochen
preview-meta-archive-password-required = „{$name}“ ist kennwortgeschützt. Geben Sie das Kennwort unter Ansicht › Archiv › „Archivkennwort eingeben“ ein, um es zu lesen
preview-meta-archive-password-incorrect = Das gespeicherte Kennwort für „{$name}“ ist falsch. Geben Sie es unter Ansicht › Archiv › „Archivkennwort eingeben“ erneut ein
preview-find-placeholder = Im Text suchen
preview-find-no-matches = Keine Treffer
preview-details-type = Typ
preview-details-size = Größe
preview-details-modified = Geändert
preview-details-attributes = Attribute
preview-details-encoding = Zeichencodierung
preview-encoding-auto = Automatisch erkennen ({ $encoding })
archive-encoding-target = Dateinamen in { $name }
archive-encoding-default = Standard ({ $code_page })
archive-encoding-default-short = Standard
preview-attr-readonly = Schreibgeschützt
preview-attr-hidden = Ausgeblendet
preview-attr-system = System
preview-attr-none = —
preview-multi = { $count ->
    [one] { $count } Element ausgewählt · { $size } insgesamt
   *[other] { $count } Elemente ausgewählt · { $size } insgesamt
}
preview-folder-items = { $count ->
    [one] { $count } Element
   *[other] { $count } Elemente
}
info-tab-details = Details
info-tab-preview = Vorschau
info-title-multi = { $count ->
    [one] { $count } Element ausgewählt
   *[other] { $count } Elemente ausgewählt
}
info-row-location = Ort
info-row-created = Erstellt
info-row-count = Elemente
info-row-total-size = Gesamtgröße
info-row-tags = Tags
info-row-link-type = Linktyp
info-row-link-target = Linkziel
info-row-link-state = Linkstatus
info-row-hard-links = Hardlinks
info-row-other-names = Weitere Namen
info-link-symbolic = Symbolischer Link
info-link-junction = Junction
info-link-target-missing = Ziel nicht gefunden
info-link-target-unchecked = Ziel nicht prüfbar
info-row-streams = Alt. Datenströme
info-stream-value = {$name} ({$size})
info-other-names-more = { $count ->
    [one] {$count} weiterer
   *[other] {$count} weitere
}
info-tags-none = Keine Tags
info-tag-add = +
cmd-search = Suchen
cmd-settings-open = Einstellungen
cmd-settings-export = Einstellungen exportieren
cmd-settings-import = Einstellungen importieren
cmd-window-center = Fenster zentrieren
cmd-notifications = Benachrichtigungsverlauf
cmd-job-list = Auftragsliste
cmd-operation-log = Vorgangsprotokoll
cmd-smb-connect = SMB-Verbindung herstellen
cmd-smb-connections = SMB-Verbindungen
cmd-sftp-connect = SFTP-Verbindung herstellen
cmd-ftp-connect = FTP-Verbindung herstellen
cmd-webdav-connect = WebDAV-Verbindung herstellen
cmd-s3-connect = S3-Verbindung herstellen
cmd-seafile-connect = Seafile-Verbindung herstellen
cmd-mega-connect = MEGA-Verbindung herstellen
cmd-m365-login = Bei Microsoft 365 anmelden
cmd-m365-logout = Von Microsoft 365 abmelden
cmd-onedrive-login = Bei OneDrive anmelden
cmd-onedrive-logout = Von OneDrive abmelden
cmd-google-drive-login = Bei Google Drive anmelden
cmd-google-drive-logout = Von Google Drive abmelden
cmd-dropbox-login = Bei Dropbox anmelden
cmd-dropbox-logout = Von Dropbox abmelden
cmd-box-login = Bei Box anmelden
cmd-box-logout = Von Box abmelden
cmd-pcloud-login = Bei pCloud anmelden
cmd-pcloud-logout = Von pCloud abmelden
cmd-cloud-manage = Cloud-Verbindungen verwalten
cmd-connection-manage = Verbindungen verwalten
cmd-nav-up = Nach oben
cmd-nav-back = Zurück
cmd-nav-forward = Vorwärts
cmd-nav-history-list = Verlaufsliste
cmd-nav-go-to-place = Zu Ort wechseln
cmd-nav-prev-drive = Vorheriges Laufwerk
cmd-nav-next-drive = Nächstes Laufwerk
cmd-edit-select-all = Alle auswählen
cmd-mark-pattern = Nach Muster markieren
cmd-mark-pattern-preset = Nach Voreinstellung markieren
cmd-mark-pattern-toggle = Letzte Mustermarkierung umschalten
cmd-mark-invert = Markierungen umkehren
cmd-mark-restore = Markierungen wiederherstellen
cmd-mark-to-end = Vom Cursor bis zum Ende markieren
cmd-mark-to-start = Vom Anfang bis zum Cursor markieren
cmd-cursor-first = Cursor auf erstes Element setzen
cmd-cursor-last = Cursor auf letztes Element setzen
cmd-extend-to-first = Auswahl bis zum ersten Element erweitern
cmd-extend-to-last = Auswahl bis zum letzten Element erweitern
cmd-mark-range-from-last = Bereich ab letzter Markierung markieren
cmd-mark-same-extension = Gleiche Erweiterung markieren
cmd-mark-same-basename = Gleichen Basisnamen markieren
cmd-mark-copy-to-other = Markierungen in anderen Bereich kopieren
cmd-mark-copy-from-other = Markierungen aus anderem Bereich kopieren
cmd-compare-mark = Nach Ordnervergleich markieren
cmd-folder-sync = Ordner synchronisieren
cmd-find-empty-folders = Leere Ordner suchen
cmd-search-saved-filter = Mit gespeichertem Filter suchen
cmd-folder-size = Ordnergröße berechnen (Summe der Inhalte)
cmd-folder-size-on-disk = Speicherbelegung berechnen (belegte Größe, Hardlinks einmal gezählt)
cmd-file-type-summary = Dateityp-Zusammenfassung (Anzahl und Größe nach Erweiterung)
cmd-export-list = Dateiliste exportieren (CSV / TSV)
cmd-file-verify = Dateien überprüfen (Hashwerte und digitale Signaturen)
cmd-create-checksum = Prüfsummendatei erstellen (.sha256 / .sha1 / .md5 / .sfv)
cmd-verify-checksum = Dateien mit einer Prüfsummendatei überprüfen
cmd-convert-text = Zeichencodierung und Zeilenenden von Textdateien stapelweise konvertieren (mit .bak-Sicherung)
cmd-rotate-image-left = Bilddatei nach links drehen
cmd-rotate-image-right = Bilddatei nach rechts drehen
cmd-sort-similar = Ausgewählte Elemente in Unterordner mit ähnlichen Namen sortieren (kopieren / verschieben)
cmd-compare-files = Mit Vergleichstool vergleichen
cmd-find-duplicates = Doppelte Dateien suchen (nach Inhalt abgeglichen)
cmd-open-terminal = Terminal hier öffnen
cmd-open-terminal-admin = Terminal hier als Administrator öffnen
cmd-open-in-explorer = Im Datei-Explorer öffnen
cmd-eject-drive = Aktuelles Laufwerk sicher entfernen
cmd-mount-as-drive = Aktuellen Ordner als Laufwerkbuchstaben bereitstellen
cmd-unmount-drive = Bereitstellung des aktuellen Laufwerks aufheben
cmd-map-network-drive = Netzlaufwerk verbinden
cmd-disconnect-network-drive = Aktuelles Netzlaufwerk trennen
cmd-user-commands = Benutzerbefehle
cmd-tag-items = Elemente mit Tags versehen (per Zifferntasten auswählen)
cmd-clear-tags = Alle Tags entfernen
cmd-new-temporary-tag = In neuem temporären Tag gruppieren
cmd-pane-sync-to-other = Anderen Bereich an diesen angleichen
cmd-pane-sync-from-other = Diesen Bereich an den anderen angleichen
cmd-pane-swap = Bereichsinhalte tauschen
cmd-view-single-pane = Einzelbereichsansicht
cmd-view-dual-pane = Zweibereichsansicht
cmd-pane-open-in-other = Im anderen Bereich öffnen
cmd-pane-focus-other = Anderen Bereich fokussieren
cmd-pane-focus-left = Linken Bereich fokussieren
cmd-pane-focus-right = Rechten Bereich fokussieren
cmd-shortcuts-help = Tastenkombinationen
cmd-edit-rename-inline = Umbenennen (direkte Bearbeitung)
cmd-select-toggle = Auswahl umschalten (zum nächsten Element)
cmd-select-all-toggle = Alle markieren / Markierung aufheben
cmd-nav-goto = Zu Speicherort wechseln
cmd-nav-root = Zum Stammverzeichnis des Laufwerks wechseln
cmd-omnibar-edit = Adressleiste fokussieren
cmd-tab-new = Neue Registerkarte
cmd-tab-close = Registerkarte schließen
cmd-tab-prev = Vorherige Registerkarte
cmd-tab-next = Nächste Registerkarte
cmd-tab-open-in-new-tab = In neuer Registerkarte öffnen
cmd-tab-duplicate = Registerkarte duplizieren
cmd-tab-move-to-other-pane = Registerkarte in anderen Bereich verschieben
cmd-tab-copy-to-other-pane = Registerkarte in anderen Bereich kopieren
cmd-tab-toggle-lock = Registerkarte sperren / entsperren
cmd-tab-rename = Registerkarte umbenennen
cmd-tab-close-others = Andere Registerkarten schließen
cmd-tab-close-left = Registerkarten links schließen
cmd-tab-close-right = Registerkarten rechts schließen
cmd-tab-reopen-closed = Geschlossene Registerkarte erneut öffnen
cmd-tab-set-save = Registerkartengruppe speichern…
cmd-tab-set-open = Registerkartengruppe öffnen (ersetzen)…
cmd-tab-set-append = Registerkartengruppe anfügen…
cmd-tab-set-delete = Registerkartengruppe löschen…
cmd-tab-list = Registerkartenliste
cmd-tab-move-left = Registerkarte nach links verschieben
cmd-tab-move-right = Registerkarte nach rechts verschieben
cmd-tab-select-1 = Erste Registerkarte auswählen
cmd-tab-select-2 = Zweite Registerkarte auswählen
cmd-tab-select-3 = Dritte Registerkarte auswählen
cmd-tab-select-4 = Vierte Registerkarte auswählen
cmd-tab-select-5 = Fünfte Registerkarte auswählen
cmd-tab-select-6 = Sechste Registerkarte auswählen
cmd-tab-select-7 = Siebte Registerkarte auswählen
cmd-tab-select-8 = Achte Registerkarte auswählen
cmd-tab-select-last = Letzte Registerkarte auswählen
cmd-tree-info = Ordnerinformationen
cmd-tree-attributes = Ordnerattribute ändern
cmd-tree-timestamp = Ordnerzeitstempel ändern
cmd-overflow = Weitere Befehle
folder-bar-overflow = Weitere Lesezeichen
drop-desc-move = Nach %1 verschieben
drop-desc-copy = Nach %1 kopieren
drop-desc-link = Verknüpfung in %1 erstellen
drop-desc-tag = Tag „%1“ hinzufügen
drop-desc-reorder = Hier neu anordnen
folder-bar-empty-hint = Keine Lesezeichen. Ordner mit Lesezeichen erscheinen hier.
shortcut-help-title = Tastenkombinationen
shortcut-help-column-keys = Taste
shortcut-help-column-action = Aktion
shortcut-help-hint = Die Tastenbelegung kann im Abschnitt [keybindings] der Datei config.toml geändert werden.
shortcut-entry-note = {$description} ({$note})
shortcut-user-command = Benutzerbefehl: {$alias}
shortcut-category-navigation = Navigation
shortcut-category-file-ops = Dateivorgänge
shortcut-category-selection = Auswahl und Markierung
shortcut-category-view = Ansicht
shortcut-category-tab = Registerkarten
shortcut-category-misc = Sonstiges
shortcut-scope-list = wenn die Liste den Fokus hat
shortcut-scope-tree = wenn die Baumansicht den Fokus hat
shortcut-scope-address-bar = bei der Eingabe in der Adressleiste
shortcut-scope-list-group = wenn die Liste gruppiert ist
shortcut-scope-preview = wenn die Vorschau den Fokus hat
shortcut-scope-preview-find = bei der Eingabe in der Suchleiste der Vorschau
shortcut-scope-preview-image = wenn die Vorschau ein Bild zeigt
shortcut-special-group-collapse = Gruppe reduzieren (der Fokus wechselt zu ihrer Kopfzeile)
shortcut-special-group-expand = Gruppe erweitern (der Fokus wechselt zu ihrem ersten Element)
shortcut-special-open = Öffnen (Ordner betreten, Dateien ausführen)
shortcut-special-parent = Zum übergeordneten Ordner wechseln
shortcut-special-cycle-focus = Fokus wechseln
shortcut-special-tree-move = Zum Knoten darüber oder darunter wechseln
shortcut-special-tree-expand = Ordner erweitern / zu einem untergeordneten Ordner wechseln
shortcut-special-tree-collapse = Ordner reduzieren / zum übergeordneten Ordner wechseln
shortcut-special-preview-find = Im Vorschautext suchen
shortcut-special-preview-find-step = Zum nächsten / vorherigen Treffer wechseln
shortcut-special-preview-rotate = Bild um 90° nach links / rechts drehen
shortcut-special-filter = Schnellfilter (die aktuelle Auflistung eingrenzen; filtert die Baumansicht, wenn diese den Fokus hat)
shortcut-special-filter-hold = Den Schnellfilter über Ordner hinweg beibehalten (Shift+Enter bei der Eingabe)
shortcut-special-search = Suchmodus (zu den Ergebnissen von search:// wechseln)
shortcut-special-palette = Befehlspalette
shortcut-special-incremental-search = Inkrementelle Suche (derselbe Buchstabe springt zum nächsten Treffer)
shortcut-special-incremental-search-back = Inkrementelle Suche rückwärts
shortcut-special-isearch-move = Vorheriger / nächster Treffer
shortcut-special-isearch-mark-all = Alle passenden Elemente markieren
shortcut-special-isearch-match-mode = Präfix- / Teilstring-Übereinstimmung umschalten
shortcut-special-isearch-marked-only = Suche nur in markierten Elementen umschalten
shortcut-scope-isearch = während der inkrementellen Suche
shortcut-special-exit-confirm = Bestätigungsdialog zum Beenden anzeigen
shortcut-special-word-delete = Vorheriges Pfadsegment löschen
about-title = Info
about-version = Version {$version}
about-build = {$profile}-Build ({$arch})
about-repository = Repository: {$url}
about-license = Lizenz: {$license}
about-open-repository = Repository öffnen
status-m365-connected = Microsoft 365: {$user}
status-m365-connected-anonymous = Microsoft 365: Verbunden
status-reauth-required = Erneute Authentifizierung erforderlich
file-type-dir = Dateiordner
file-type-file = {$ext}-Datei
file-type-file-generic = Datei
file-date-unknown = ----
group-header-count = ({$count})
group-name-digits = 0-9
group-name-symbols = Symbole
group-name-other = Sonstige
group-date-today = Heute
group-date-yesterday = Gestern
group-date-this-week = Diese Woche
group-date-last-week = Letzte Woche
group-date-this-month = Diesen Monat
group-date-this-year = Dieses Jahr
group-date-older = Älter
group-date-unknown = Unbekanntes Datum
group-size-empty = 0 Bytes
group-size-small = Klein (unter 1 MB)
group-size-medium = Mittel (unter 128 MB)
group-size-large = Groß (unter 1 GB)
group-size-huge = Riesig (1 GB und mehr)
group-metadata-none = Kein Wert
group-dimensions-small = Klein (bis VGA)
group-dimensions-medium = Mittel (bis Full HD)
group-dimensions-large = Groß (bis 4K)
group-dimensions-huge = Riesig (über 4K)
group-pages-one = 1 Seite
group-pages-few = 2–10 Seiten
group-pages-many = 11–100 Seiten
group-pages-lots = 101+ Seiten
op-duplicate-title = Duplizieren
op-duplicate-count-label = Kopien
op-apply-viewprops-title = Ansichtseinstellungen anwenden
op-find-duplicates-title = Duplikate suchen
op-filtered-delete-scan-title = Dateien für das gefilterte Löschen werden geprüft
op-copy-title = Kopieren nach...
op-move-title = Verschieben nach...
op-compare-content-title = Inhalte werden verglichen
op-fetch-for-diff-title = Dateien für das Vergleichstool werden abgerufen
op-fetch-for-edit-title = Datei zum Bearbeiten wird abgerufen
op-fetch-for-open-title = Datei zum Öffnen wird abgerufen
op-edit-write-back-title = Bearbeitete Datei wird hochgeladen
op-resolve-shortcut-title = Verknüpfung öffnen
dialog-property-title = Attribute ändern: {$filename}
dialog-property-readonly = Schreibgeschützt
dialog-property-hidden = Ausgeblendet
dialog-property-system = System
dialog-property-archive = Archiv
dialog-property-not-indexed = Inhalt nicht indiziert
dialog-property-compressed = Komprimiert
dialog-property-encrypted = Verschlüsselt
common-ok = OK
common-cancel = Abbrechen
common-close = Schließen
dialog-compare-title = Nach Ordnervergleich markieren
dialog-compare-other-pane = Anderer Bereich: {$path}
dialog-compare-missing = Elemente, die im anderen Bereich fehlen
dialog-compare-newer = Elemente, die neuer sind als im anderen Bereich
dialog-compare-size-differs = Elemente mit abweichender Größe
dialog-compare-exists = Elemente, die auch im anderen Bereich vorhanden sind
dialog-compare-same-name-size = Dateien mit gleichem Namen und gleicher Größe
dialog-compare-content-equal = Dateien mit identischem Inhalt (liest Dateien)
dialog-timestamp-title = Zeitstempel ändern
dialog-timestamp-created = Erstellungsdatum ändern
dialog-timestamp-modified = Änderungsdatum ändern
dialog-timestamp-accessed = Letzten Zugriff ändern
dialog-timestamp-mode-absolute = Festlegen auf
dialog-timestamp-mode-relative = Anpassen um
dialog-timestamp-shift-hint = J:M:T H:M:S oder H:M:S nur für die Uhrzeit. Jede Gruppe hat ihr eigenes Vorzeichen. Beispiel: -0:0:1 -1:0:0 = 1 Tag und 1 Stunde früher
dialog-timestamp-shift-invalid = Der Anpassungswert hat kein lesbares Format. Schreiben Sie J:M:T H:M:S, mit jeweils drei durch : getrennten Zahlen pro Gruppe.
dialog-timestamp-unrepresentable = Dieses Datum mit Uhrzeit kann nicht festgelegt werden. Es liegt vor dem 01.01.1601 00:00 UTC oder existiert in dieser Zeitzone wegen einer Sommerzeitumstellung nicht.
dialog-attr-target-multiple = { $count ->
    [one] { $count } Element
   *[other] { $count } Elemente
}
dialog-tags-title = Tags verwalten
dialog-tags-label-name = Name
dialog-tags-label-color = Farbe
dialog-tags-temporary = Temporär (wird beim Beenden verworfen)
dialog-tags-btn-add = Hinzufügen
dialog-tags-btn-update = Aktualisieren
dialog-tags-btn-delete = Löschen
dialog-tags-btn-close = Schließen
dialog-tags-delete-confirm-title = Tag löschen
dialog-tags-delete-confirm = { $count ->
    [one] Das Tag „{ $name }“ löschen? Es wird von { $count } Element entfernt. Fortfahren?
   *[other] Das Tag „{ $name }“ löschen? Es wird von { $count } Elementen entfernt. Fortfahren?
}
dialog-tags-confirm-demote-title = Tag temporär machen
dialog-tags-confirm-demote = { $count ->
    [one] Wenn „{ $name }“ temporär gemacht wird, werden das Tag und seine { $count } Zuweisung nicht mehr gespeichert; beide werden beim Beenden der App verworfen. Fortfahren?
   *[other] Wenn „{ $name }“ temporär gemacht wird, werden das Tag und seine { $count } Zuweisungen nicht mehr gespeichert; sie werden beim Beenden der App verworfen. Fortfahren?
}
dialog-tags-sweep-confirm-title = Fehlende Zuweisungen bereinigen
dialog-tags-sweep-confirm = { $count ->
    [one] { $count } Zuweisung verweist auf ein Element, das nicht mehr existiert. Das zugehörige Tag wird entfernt. Fortfahren?
   *[other] { $count } Zuweisungen verweisen auf Elemente, die nicht mehr existieren. Die zugehörigen Tags werden entfernt. Fortfahren?
}
dialog-tag-rules-title = Regeln für automatisches Tagging
dialog-tag-rules-label-tag = Anzuwendendes Tag
dialog-tag-rules-label-condition = Bedingung (z. B. *.bak size:>1MB)
dialog-tag-rules-label-under = Ort (dieser Ordner und darunter)
dialog-tag-rules-check-enabled = Diese Regel aktivieren
dialog-tag-rules-hint = Verwenden Sie m/…/ für einen regulären Ausdruck; mit * oder ? muss der Name vollständig übereinstimmen (mehrere durch ; trennen); andernfalls gilt eine Teilzeichenfolge. content: / empty: / tag: können nicht verwendet werden.
dialog-tag-rules-btn-add = Hinzufügen
dialog-tag-rules-btn-update = Aktualisieren
dialog-tag-rules-btn-delete = Löschen
dialog-tag-rules-btn-close = Schließen
dialog-tag-rules-list-item = { $tag } <- { $condition }
dialog-tag-rules-list-item-disabled = { $rule } (deaktiviert)
dialog-tag-rules-under-suffix = @{ $under }
dialog-tag-rules-need-a-tag = Erstellen Sie zuerst ein Tag (Tags verwalten...).
dialog-tag-rules-needs-a-condition = Weder eine Bedingung noch ein Ort ist festgelegt. So würde diese Regel auf jedes Element zutreffen.
dialog-tag-rules-dropped-tokens = Diese Bedingungen können in einer Regel für automatisches Tagging nicht verwendet werden und werden entfernt: { $tokens }. (Bedingungen, die Dateiinhalte lesen oder Unterordner durchlaufen müssen, Bedingungen, die sich auf Tags selbst beziehen, und Bedingungen, die den Suchbereich festlegen (in: / exclude:), sind nicht verfügbar.)
tag-color-red = Rot
tag-color-orange = Orange
tag-color-yellow = Gelb
tag-color-green = Grün
tag-color-blue = Blau
tag-color-purple = Violett
tag-color-gray = Grau
dialog-registered-folders-title = Lesezeichen
dialog-registered-folders-btn-go = Öffnen
dialog-registered-folders-btn-move = Verschieben
dialog-registered-folders-btn-copy = Kopieren
dialog-registered-folders-btn-delete = Löschen
dialog-registered-folders-btn-up = ↑
dialog-registered-folders-btn-down = ↓
dialog-registered-folders-btn-close = Schließen
dialog-registered-folders-btn-cascade = Baumansicht durchsuchen…
toolbar-up = Nach oben
toolbar-copy = Kopieren
toolbar-move = Verschieben
toolbar-delete = Löschen
toolbar-rename = Umbenennen
toolbar-mkdir = Neuer Ordner
toolbar-unpack = Extrahieren
op-run-title = Ausführen
op-compress-title = Komprimieren
op-compress-format-label = Format
op-compress-level-label = Stufe
op-compress-level-store = Speichern (keine Komprimierung)
op-compress-level-fastest = Am schnellsten
op-compress-level-fast = Schnell
op-compress-level-normal = Normal
op-compress-level-good = Gut
op-compress-level-best = Beste
op-compress-password-label = Kennwort
op-compress-separate = Für jedes ausgewählte Element ein eigenes Archiv erstellen (nach dem jeweiligen Element benannt)
op-extract-title = Extrahieren
op-create-dir-move-selection = Die ausgewählten Elemente hineinverschieben
op-create-dir-enter-created = Den neuen Ordner nach dem Erstellen öffnen
op-extract-skip-single-root = Den obersten Ordner überspringen, wenn das Archiv nur einen enthält
op-transfer-conflict-label = Konflikt
op-transfer-conflict-ask = Nachfragen
op-transfer-conflict-overwrite = Überschreiben
op-transfer-conflict-skip = Überspringen
op-transfer-conflict-keep-both = Beide behalten
op-transfer-conflict-newer = Das Neuere behalten
op-transfer-verify = Nach dem Kopieren überprüfen(&V)
op-transfer-verify-move = Vor dem Löschen der Quelle überprüfen(&V)
op-transfer-as-name-label = Name
op-link-mode-label = Typ
op-link-mode-symbolic = Symbolischer Link
op-link-mode-hard = Hardlink / Junction
op-link-relative = Das Ziel als relativen Pfad speichern (nur bei symbolischen Links)
op-rename-assist-button = Hilfsmittel(&A)...
op-rename-assist-date = Heutiges Datum einfügen
op-rename-assist-datetime = Aktuelles Datum und aktuelle Uhrzeit einfügen
op-rename-assist-paste-whole = Ursprünglichen Namen einfügen (vollständig)
op-rename-assist-paste-stem = Ursprünglichen Namen einfügen (ohne Erweiterung)
op-rename-assist-paste-ext = Ursprünglichen Namen einfügen (nur Erweiterung)
op-rename-assist-strip-copy = Suffixe „Kopie“ / (2) entfernen
op-rename-assist-strip-leading-digits = Führende Ziffern entfernen
op-rename-assist-strip-trailing-digits = Nachgestellte Ziffern entfernen
archive-password-title = Kennwort eingeben
archive-password-prompt = „{$name}“ ist kennwortgeschützt.
archive-password-retry-prompt = Falsches Kennwort. Geben Sie das Kennwort für „{$name}“ erneut ein.
archive-password-entry-prompt = Geben Sie das Kennwort für „{$name}“ ein.
archive-password-label = Kennwort
dialog-exclude-title-copy = Kopieren unter Ausschluss von Mustern
dialog-exclude-title-move = Verschieben unter Ausschluss von Mustern
dialog-exclude-label = Muster ausschließen
dialog-exclude-hint = Trennen Sie mehrere Muster mit ;. Die Muster werden mit Platzhaltern auf den Namen angewendet; ein abschließendes / beschränkt sie auf Ordner (Beispiel: *.tmp;node_modules/).
op-split-title = Datei teilen
op-split-size-label = Teilgröße
split-size-note-floppy = Diskette
split-size-note-mail = E-Mail-Anhang
split-size-note-cd = CD-R
split-size-note-fat32 = FAT32-Grenze
op-join-title = Dateien zusammenfügen
op-restore-title = Wiederherstellen
op-discard-virtual-trash-title = Aus dem Virtuellen Papierkorb endgültig löschen
op-create-file = Datei erstellen
op-create-from-template = Aus Vorlage erstellen
op-create-files-from-template = Dateien aus Vorlage erstellen
shellnew-generic-type = {$ext}-Datei
shellnew-item-name = Neu: {$kind}
op-change-attributes = Attribute ändern
op-update-timestamps = Zeitstempel ändern
op-unblock = Entsperren
error-io = E/A-Fehler aufgetreten: {$message}
error-io-title = E/A-Fehler
error-permission-denied = Zugriff verweigert: {$message}
error-permission-denied-title = Zugriff verweigert
error-path-not-found = Pfad nicht gefunden: {$message}
error-path-not-found-title = Pfad nicht gefunden
error-already-exists = Bereits vorhanden: {$message}
error-already-exists-title = Bereits vorhanden
error-server-renamed = {$requested}: Der Name wurde soeben vergeben, daher hat der Server das Element {$actual} genannt. Es bleibt unter diesem Namen auf dem Server.
error-server-renamed-title = Vom Server anders benannt
error-invalid-path = Ungültiger Pfad: {$message}
error-invalid-path-title = Ungültiger Pfad
error-unsupported-scheme = Dieses Schema wird nicht unterstützt: {$scheme}
error-unsupported-url = Diese URL kann nicht geöffnet werden: {$url}
error-sharing-link-not-in-account = Dieser freigegebene Link verweist auf ein Element, das sich nicht in Ihrer Dropbox befindet. Nur von Ihnen erstellte Links können geöffnet werden: {$url}
error-sharing-link-no-children = Elemente unter einem Freigabelink können nicht über ihren Namen angesprochen werden. Öffnen Sie zuerst den Freigabelink und wählen Sie das Element dann aus der Liste aus: {$name}
error-volume-label-not-found = Es wurde kein Laufwerk mit der Datenträgerbezeichnung „{$label}“ gefunden.
error-volume-label-ambiguous = Mehrere Laufwerke haben die Datenträgerbezeichnung „{$label}“ ({$roots}).
error-alias-subpath-unsupported = Das Ziel des Alias „{$alias}“ kann keinen Unterpfad aufnehmen.
error-location-alias-not-found = Es wurde kein Ordneralias mit dem Namen „{$alias}“ gefunden.
error-location-alias-not-found-root-hint = Es wurde kein Ordneralias mit dem Namen „{$alias}“ gefunden. Um auf das Stammverzeichnis des Laufwerks zu verweisen, beginnen Sie den Pfad mit „\“.
error-operation-cancelled = Vorgang abgebrochen.
error-authentication = Authentifizierungsfehler: {$message}
error-authentication-cancelled = Authentifizierung abgebrochen.
error-unauthorized = Ihre Anmeldung ist nicht mehr gültig. Bitte melden Sie sich erneut an.
error-scope-insufficient = Unzureichende Berechtigungen (Bereiche) für {$service}. Bitte melden Sie sich ab und wieder an und erteilen Sie alle angeforderten Berechtigungen.
error-filesystem-retired = Die Verbindung zu {$endpoint} wurde getrennt oder entfernt. Verbinden Sie sich erneut, um fortzufahren.
error-credentials-not-configured = Die Anmeldeinformationen für {$service} (client_id / client_secret) sind nicht registriert. Bitte registrieren Sie sie im Dialogfeld „Einstellungen“ unter „{$service}“.
error-credentials-not-configured-dropbox = Es ist kein Dropbox-App-Schlüssel (client_id) registriert. Legen Sie den App-Schlüssel einer von Ihnen in der Dropbox App Console erstellten App im Dialogfeld „Einstellungen“ unter „Erweitert › Alle Einstellungen“ als dropbox.client_id fest (oder als [dropbox] client_id in config.toml) und starten Sie NextFiler anschließend neu.
error-device-not-connected = Das Gerät {$name} ist nicht verbunden. Verbinden Sie es mit einem USB-Kabel und wählen Sie auf dem Gerät „Dateiübertragung“.
error-no-media-in-drive = Im Laufwerk {$name} befindet sich kein Datenträger. Legen Sie einen Datenträger ein und versuchen Sie es erneut.
error-device-busy = Das Gerät {$name} ist mit einer anderen Übertragung beschäftigt und kann derzeit nicht gelesen werden. Versuchen Sie es nach Abschluss der Übertragung erneut.
error-device-unresponsive = Das Gerät {$name} antwortet nicht. Falls eine andere App darauf zugreift, schließen Sie diese App und versuchen Sie es erneut. Falls es sich weiterhin nicht öffnen lässt, entsperren Sie das Gerät und stellen Sie die USB-Verwendung, sofern wählbar, von „Dateiübertragung“ auf eine andere Option und zurück. Andernfalls oder wenn das nicht hilft, verbinden Sie das USB-Kabel neu.
error-device-storage-unavailable = Der Speicher des Geräts {$name} ist nicht sichtbar. Entsperren Sie das Gerät und wählen Sie „Dateiübertragung“, falls es fragt, wofür USB verwendet werden soll.
error-connection-not-registered = Sie sind noch nicht mit {$endpoint} verbunden (möglicherweise sind die Verbindung oder ihre Anmeldeinformationen nicht gespeichert). Stellen Sie die Verbindung über das Menü „Netzwerk“ her.
error-connection-ambiguous = Für { $endpoint } sind { $count } Verbindungen gespeichert. Geben Sie den Benutzernamen (bei S3 die Zugriffsschlüssel-ID) in die Adresse ein, um eine auszuwählen.
cloud-google-drive-credentials-title = Google Drive-Anmeldeinformationen
cloud-box-credentials-title = Box-Anmeldeinformationen
cloud-dropbox-credentials-title = Dropbox-Anmeldeinformationen
auth-dialog-title = Bei {$service} anmelden
auth-dialog-message = Bitte schließen Sie die Authentifizierung in Ihrem Browser ab
auth-dialog-description = Eine Anmeldeseite von {$service} wird in Ihrem Standardbrowser geöffnet. Bitte schließen Sie dieses Fenster erst, wenn die Authentifizierung abgeschlossen ist.
auth-callback-success-title = Authentifizierung abgeschlossen
auth-callback-success-message = Sie können zu NextFiler zurückkehren.
auth-callback-denied-title = Authentifizierung abgebrochen
auth-callback-denied-message = Sie sind nicht angemeldet. Sie können zu NextFiler zurückkehren.
auth-callback-failed-title = Die Authentifizierung konnte nicht abgeschlossen werden
auth-callback-failed-message = Sie sind nicht angemeldet. Kehren Sie zu NextFiler zurück und versuchen Sie es erneut.
auth-callback-close-hint = Sie können diese Registerkarte bedenkenlos manuell schließen.
menu-network = Netzwerk(&N)
menu-microsoft365-login = Bei Microsoft 365 anmelden(&M)
menu-microsoft365-logout = Von Microsoft 365 abmelden(&M)
menu-onedrive-personal-login = Bei OneDrive (Privat) anmelden(&P)
menu-onedrive-personal-logout = Von OneDrive (Privat) abmelden(&P)
menu-google-drive-login = Bei Google Drive anmelden(&G)
menu-google-drive-logout = Von Google Drive abmelden(&G)
menu-dropbox-login = Bei Dropbox anmelden(&D)
menu-dropbox-logout = Von Dropbox abmelden(&D)
menu-box-login = Bei Box anmelden(&B)
menu-box-logout = Von Box abmelden(&B)
menu-pcloud-login = Bei pCloud anmelden(&L)
menu-pcloud-logout = Von pCloud abmelden(&L)
error-archive = Archivfehler: {$message}
archive-nested-too-large = Das verschachtelte Archiv ist zu groß zum Öffnen (Grenze {$limit} MB): {$name}
error-archive-entry-too-large = Der Archiveintrag überschreitet die Lesegrenze: {$name}
error-archive-format-unsupported = Das Extrahieren unterstützt dieses Archivformat nicht: {$name}. Öffnen Sie das Archiv, um es zu durchsuchen, und kopieren Sie den Inhalt heraus.
error-archive-password-required = Dieses Archiv ist kennwortgeschützt: {$name}
error-archive-password-incorrect = Falsches Kennwort: {$name}
error-archive-integrity-failed = Der Archivinhalt konnte nicht wiederhergestellt werden; das Archiv ist möglicherweise beschädigt: {$name}
error-archive-password-unsupported-format = Dieses Format unterstützt keine Kennwörter: {$format}
error-split-too-many-parts = Die Teilgröße {$size} würde zu viele Dateien erzeugen. Geben Sie eine größere Größe an (zum Beispiel 10MB).
error-split-parts-missing = Ein Teil der Folge fehlt: {$name}
error-split-parts-ambiguous = Mehrere Teile haben diesen Namen, daher ist unklar, welcher gelesen werden soll: {$name}
error-config = Konfigurationsfehler: {$message}
error-sharepoint = SharePoint-Fehler aufgetreten: {$message}
error-onedrive = OneDrive-Fehler aufgetreten: {$message}
error-google-drive = Google Drive-Fehler aufgetreten: {$message}
error-google-drive-not-downloadable = Dieses Element hat keinen binären Inhalt zum Herunterladen. Formate, die Drive nicht exportieren kann, etwa Google Forms und Sites, existieren nur innerhalb von Drive und lassen sich nicht herausnehmen. Öffnen Sie das Element stattdessen in Ihrem Browser.
error-google-drive-not-downloadable-named = „{$name}“ hat keinen binären Inhalt zum Herunterladen. Formate, die Drive nicht exportieren kann, etwa Google Forms und Sites, existieren nur innerhalb von Drive und lassen sich nicht herausnehmen. Öffnen Sie das Element stattdessen in Ihrem Browser.
error-google-drive-export-too-large = Dieses Element ist zu groß zum Exportieren. Drive begrenzt den Export von Dateien der Google Docs-Editoren auf 10 MB. Öffnen Sie das Element stattdessen in Ihrem Browser und laden Sie es dort herunter.
error-google-drive-export-too-large-named = „{$name}“ ist zu groß zum Exportieren. Drive begrenzt den Export von Dateien der Google Docs-Editoren auf 10 MB. Öffnen Sie das Element stattdessen in Ihrem Browser und laden Sie es dort herunter.
error-dropbox = Dropbox-Fehler aufgetreten: {$message}
error-box = Box-Fehler aufgetreten: {$message}
error-pcloud = pCloud-Fehler aufgetreten: {$message}
error-mega = MEGA-Fehler aufgetreten: {$message}
error-unknown = Unbekannter Fehler: {$message}
error-internal = Interner Fehler: {$message}
error-invalid-file-name = Ungültiger Dateiname: {$name}
error-untrashable-name = Diese Elemente können nicht in den Papierkorb verschoben werden: {$names}
    Mit Shift+Delete löschen Sie sie endgültig (dies kann nicht rückgängig gemacht werden).
error-virtual-trash-too-large = Diese Elemente überschreiten die Grenze des Virtuellen Papierkorbs ({$limit}) und wurden nicht gelöscht: {$names}
    Mit Shift+Delete löschen Sie sie endgültig (dies kann nicht rückgängig gemacht werden).
error-items-not-deleted = Diese Elemente wurden nicht gelöscht: {$names}
    Sie sind möglicherweise bereits nicht mehr vorhanden, oder eine andere App verwendet sie.
error-items-not-deleted-access-denied = Diese Elemente wurden nicht gelöscht: {$names}
    Zugriff verweigert. An Orten, die Administratorberechtigung erfordern, wählen Sie in der Windows-Eingabeaufforderung „Fortsetzen“, um sie zu löschen.
error-write-access-denied = Der Zugriff auf {$path} wurde verweigert.
    An Orten, die Administratorberechtigung erfordern, kann NextFiler diesen Vorgang nicht mit erhöhten Rechten ausführen. Verwenden Sie eine andere Möglichkeit, die mit Administratorberechtigung ausgeführt werden kann.
error-items-not-deleted-in-use = Diese Elemente wurden nicht gelöscht: {$names}
    Sie sind geöffnet in:
    {$apps}
    Wenn Sie die App schließen, können Sie sie möglicherweise löschen.
error-file-in-use = {$name} wird verwendet von: {$apps}
    Schließen Sie die App und versuchen Sie es erneut.
error-items-not-transferred = Diese Elemente wurden nicht übertragen: {$names}
    Sie lassen sich bearbeiten, wenn Sie einen abschließenden Punkt oder ein Leerzeichen entfernen oder reservierte Gerätenamen (CON und ähnliche) vermeiden. Möglicherweise sind sie auch bereits nicht mehr vorhanden.
error-attributes-not-changed = Die Attribute dieser Elemente wurden nicht geändert: {$names}. Ursache: {$cause}
error-attributes-not-changed-mixed = Die Attribute dieser Elemente wurden nicht geändert: {$names}. Ursache des ersten Fehlers: {$cause}
error-timestamps-not-changed = Die Zeitstempel dieser Elemente wurden nicht geändert: {$names}. Ursache: {$cause}
error-timestamps-not-changed-mixed = Die Zeitstempel dieser Elemente wurden nicht geändert: {$names}. Ursache des ersten Fehlers: {$cause}
error-items-not-synced = Diese Elemente wurden nicht synchronisiert: {$names}. Ursache: {$cause}
error-items-not-synced-mixed = Diese Elemente wurden nicht synchronisiert: {$names}. Ursache des ersten Fehlers: {$cause}
error-text-undecodable = Enthält Bytes, die nicht als {$encoding} gelesen werden können. Geben Sie die Quellcodierung erneut an
error-text-unmappable = Enthält ein Zeichen, das in {$target} nicht dargestellt werden kann: „{$ch}“
error-text-file-too-large = Dateien über {$limit_mib} MiB können nicht konvertiert werden
error-image-rotate-failed = {$name} konnte nicht gedreht werden. Die Datei ist möglicherweise beschädigt oder wird von einem anderen Programm verwendet
error-image-rotate-link = {$name} ist ein Link und kann nicht gedreht werden. Der Link wurde unverändert belassen
error-text-not-converted = Diese Dateien wurden nicht konvertiert: {$names}. Ursache: {$cause}
error-text-not-converted-mixed = Diese Dateien wurden nicht konvertiert: {$names}. Ursache des ersten Fehlers: {$cause}
error-image-not-rotated = Diese Bilder wurden nicht gedreht: {$names}. Ursache: {$cause}
error-image-not-rotated-mixed = Diese Bilder wurden nicht gedreht: {$names}. Ursache des ersten Fehlers: {$cause}
error-decrypt-key-unavailable = Die Verschlüsselung kann nicht entfernt werden (auch zum Komprimieren eines verschlüsselten Elements muss sie zuvor entfernt werden). Dieses Konto verfügt möglicherweise nicht über das Zertifikat (EFS-Schlüssel) des Benutzers, der das Element verschlüsselt hat, oder der Schreibzugriff wird verweigert. Ohne den Schlüssel hilft auch die Ausführung als Administrator nicht.
error-acl-not-adjusted = Die Zugriffssteuerung für diese Elemente konnte nicht angepasst werden: {$names}
    Die Elemente selbst wurden übertragen. Ihre Berechtigungen entsprechen dem, was Windows vergeben hätte; prüfen Sie bei Bedarf die Eigenschaften im Explorer.
error-unaddressable-destination = In diesen Ordner kann nicht übertragen werden: {$name}
    Entfernen Sie den abschließenden Punkt oder das Leerzeichen aus dem Ordnernamen oder vermeiden Sie reservierte Gerätenamen (CON und ähnliche).
error-title-default = Fehler
error-unsupported = Nicht unterstützter Vorgang.
error-search-unsupported = {$message}
search-unsupported-cloud-content = Die Inhaltssuche ist hier nicht verfügbar
search-unsupported-recycle-condition = Diese Bedingung kann im Papierkorb nicht verwendet werden
search-everything-no-reply = Everything hat nicht geantwortet. Die Suche wurde nicht abgeschlossen; versuchen Sie es erneut oder deaktivieren Sie Everything unter Einstellungen > Suche > Index.
search-unsupported-base = Von diesem Ort aus kann nicht gesucht werden
search-unsupported-in-location = Für diesen Ort können keine Suchordner (in:) angegeben werden
search-unsupported-in-not-local = Als Suchordner (in:) können nur lokale Ordner angegeben werden: { $root }
search-unsupported-cloud-exclude-content = Ausschlussmuster (exclude:) können nicht mit der Inhaltssuche in der Cloud kombiniert werden
error-overwrite-unsupported = { $name } kann nicht überschrieben werden, da das Ziel das Überschreiben nicht unterstützt. Kopieren oder verschieben Sie es unter einem anderen Namen, oder löschen Sie zuerst das Zielelement.
error-file-too-large-for-fs = „{$name}“ ist 4 GB oder größer und kann nicht auf einem {$fs}-Ziel abgelegt werden
error-shell-enum-unsupported = Der Inhalt kann nicht angezeigt werden: {$name}
error-recycle-bin-item-not-openable = Elemente im Papierkorb können nicht geöffnet werden. Stellen Sie sie zuerst wieder her.
error-restore-failed = Einige Elemente konnten nicht aus dem Papierkorb wiederhergestellt werden ({$count}). Ihre ursprünglichen Speicherorte sind möglicherweise nicht mehr vorhanden.
error-recycle-bin-delete-failed = Einige Elemente wurden im Papierkorb nicht gefunden ({$count}). Möglicherweise hat eine andere App sie zuvor gelöscht.
error-external-open = Das Öffnen mit einer externen App ({$scheme}) ist fehlgeschlagen. Prüfen Sie, ob die entsprechende App installiert ist.
error-elevation-failed = Der Start als Administrator ist fehlgeschlagen ({$message}).
error-elevation-untrusted = Es konnte kein Terminal als Administrator gestartet werden. Die gefundenen ausführbaren Dateien befinden sich an Orten, die Nichtadministratoren ersetzen können, und werden daher nicht für die Erhöhung der Rechte verwendet.
error-external-open-unavailable = Es konnte keine URL zum Öffnen dieser Datei ermittelt werden.
error-edit-action-unavailable = Dieser Datei ist keine Anwendung zum Bearbeiten zugeordnet.
error-shortcut-target-not-found = Das Ziel der Verknüpfung wurde nicht gefunden: {$path}
error-symlink-target-not-found = Das Ziel des symbolischen Links „{$name}“ wurde nicht gefunden.
error-symlink-target-unreadable = Das Ziel des symbolischen Links „{$name}“ konnte nicht geprüft werden.
error-link-privilege-required = Zum Erstellen eines symbolischen Links ist der Entwicklermodus oder die Ausführung als Administrator erforderlich.
error-hardlink-across-volumes = Ein Hardlink kann nur auf demselben Volume wie das Original erstellt werden.
error-link-replaces-source = Der Link würde sein eigenes Ziel ersetzen: {$name}
error-link-replace-kept-aside = Das vorhandene Element „{$name}“ konnte nach dem fehlgeschlagenen Ersetzen durch den Link nicht unter seinem ursprünglichen Namen zurückgesetzt werden. Es wurde als „{$kept_as}“ beibehalten. Ursache: {$cause}
error-link-replace-kept-aside-link-left = Das vorhandene Element „{$name}“ konnte nach dem fehlgeschlagenen Ersetzen durch den Link nicht unter seinem ursprünglichen Namen zurückgesetzt werden. Es wurde als „{$kept_as}“ beibehalten. Der erstellte Link bleibt unter dem ursprünglichen Namen „{$name}“ bestehen (er konnte nicht entfernt werden: {$link_cause}). Mit „Rückgängig“ wird dieser Link entfernt. Ursache des fehlgeschlagenen Ersetzens: {$cause}
error-link-replace-kept-aside-link-left-no-undo = Das vorhandene Element „{$name}“ konnte nach dem fehlgeschlagenen Ersetzen durch den Link nicht unter seinem ursprünglichen Namen zurückgesetzt werden. Es wurde als „{$kept_as}“ beibehalten. Der erstellte Link bleibt unter dem ursprünglichen Namen „{$name}“ bestehen (er konnte nicht entfernt werden: {$link_cause}). Ursache des fehlgeschlagenen Ersetzens: {$cause}
error-link-replace-kept-aside-link-maybe-left = Das vorhandene Element „{$name}“ konnte nach dem fehlgeschlagenen Ersetzen durch den Link nicht unter seinem ursprünglichen Namen zurückgesetzt werden. Es wurde als „{$kept_as}“ beibehalten. Der erstellte Link ist möglicherweise unter dem ursprünglichen Namen „{$name}“ noch vorhanden (er konnte nicht entfernt werden: {$link_cause}; ob er noch vorhanden ist, konnte nicht geprüft werden). Falls er noch vorhanden ist, wird er mit „Rückgängig“ entfernt. Ursache des fehlgeschlagenen Ersetzens: {$cause}
error-link-replace-kept-aside-link-maybe-left-no-undo = Das vorhandene Element „{$name}“ konnte nach dem fehlgeschlagenen Ersetzen durch den Link nicht unter seinem ursprünglichen Namen zurückgesetzt werden. Es wurde als „{$kept_as}“ beibehalten. Der erstellte Link ist möglicherweise unter dem ursprünglichen Namen „{$name}“ noch vorhanden (er konnte nicht entfernt werden: {$link_cause}; ob er noch vorhanden ist, konnte nicht geprüft werden). Ursache des fehlgeschlagenen Ersetzens: {$cause}
error-link-undo-replaced = Mit „Rückgängig“ wurden diese Links nicht gelöscht, da sie durch ein anderes Element ersetzt worden waren: {$replaced}
error-link-undo-held = Durch „Rückgängig“ wurden diese Links beibehalten, weil nicht geprüft werden konnte, ob sie noch vorhanden sind. Führen Sie „Rückgängig“ erneut aus, sobald die Verbindung wieder besteht, um sie zu löschen: {$held}
error-link-undo-replaced-and-held = Durch „Rückgängig“ wurden diese Links nicht gelöscht, weil sie durch ein anderes Element ersetzt wurden: {$replaced}. Diese Links wurden beibehalten, weil nicht geprüft werden konnte, ob sie noch vorhanden sind. Führen Sie „Rückgängig“ erneut aus, sobald die Verbindung wieder besteht, um sie zu löschen: {$held}
error-smb-connection = SMB-Verbindungsfehler: {$message}
error-smb-connection-title = SMB-Verbindungsfehler
error-smb-auth = Authentifizierung fehlgeschlagen: {$server}
error-smb-auth-title = SMB-Authentifizierungsfehler
error-smb-timeout = Zeitüberschreitung bei der Verbindung: {$server}
error-smb-timeout-title = SMB-Zeitüberschreitung
error-network-unreachable = Der Server { $server } ist nicht erreichbar (keine Antwort). Überprüfen Sie die Netzwerkverbindung und ob der Server ausgeführt wird.
error-detail-migemo-loader-start-failed = Das Laden des Wörterbuchs konnte nicht gestartet werden
error-detail-not-signed-in = Nicht angemeldet
error-detail-token-refresh-failed = Das Token konnte nicht aktualisiert werden. Bitte melden Sie sich erneut an.
error-detail-token-refresh-unavailable = Der Anmeldedienst war zum Aktualisieren des Tokens nicht erreichbar. Prüfen Sie die Netzwerkverbindung und versuchen Sie es erneut. ({$message})
error-detail-no-refresh-token = Es ist kein Aktualisierungstoken verfügbar
error-detail-background-refresh-failed = Die Token-Aktualisierung im Hintergrund ist fehlgeschlagen: {$message}
error-detail-browser-launch-failed = Der Browser konnte nicht gestartet werden
error-detail-auth-timeout = Zeitüberschreitung
error-detail-nested-archive-name = Der Name des verschachtelten Archivs kann nicht ermittelt werden: {$path}
error-detail-temp-dir-create-failed = Ein temporärer Ordner konnte nicht erstellt werden: {$message}
error-detail-temp-file-create-failed = Eine temporäre Datei konnte nicht erstellt werden: {$message}
error-detail-nested-archive-extract-failed = Das verschachtelte Archiv konnte nicht extrahiert werden: {$message}
error-detail-no-folder-name = Der Ordnername fehlt
error-detail-archive-write-encrypted = Das Schreiben in ein Archiv mit verschlüsselten Einträgen wird nicht unterstützt
error-detail-archive-write-zip64 = Das Schreiben in Archive mit mehr als 4 GiB oder mit 65.535 oder mehr Einträgen (ZIP64) wird nicht unterstützt
error-detail-archive-write-layout = In dieses Archivlayout (selbstextrahierend oder geteilt) kann nicht geschrieben werden
error-detail-archive-write-replace-failed = Das Archiv konnte nicht ersetzt werden; möglicherweise wird es von einem anderen Programm verwendet
error-detail-archive-write-corrupt = Das Archiv scheint beschädigt zu sein und kann nicht beschrieben werden: {$message}
error-detail-archive-write-batch-ended = Das Schreiben in das Archiv wurde nicht abgeschlossen, weil der Vorgang zuvor beendet wurde
error-detail-archive-move-into-itself = Ein Archiv (oder ein Ordner, der es enthält) kann nicht in dieses Archiv verschoben werden
error-detail-move-onto-itself = Quelle und Ziel des Verschiebens sind identisch
error-detail-exe-path-unavailable = Der Pfad der ausführbaren Datei kann nicht ermittelt werden: {$message}
error-detail-jump-list-update-failed = Die Sprungliste konnte nicht aktualisiert werden: {$message}
error-detail-job-panicked = Der Auftrag wurde unerwartet beendet: {$message}
error-detail-git-status-failed = „git status“ kann nicht ausgeführt werden
error-detail-shortcut-create-failed = Die Verknüpfung konnte nicht erstellt werden: {$message}
error-detail-smb-access-denied = Zugriff verweigert: {$path}
error-detail-smb-server-unreachable = Es kann keine Verbindung zum Server hergestellt werden: {$path}
error-detail-smb-session-disconnected = Die Sitzung wurde getrennt: {$path}
error-detail-smb-share-not-found = Der Freigabename wurde nicht gefunden: {$path}
error-detail-smb-network-unreachable = Das Netzwerk ist nicht erreichbar: {$path}
error-detail-smb-not-authenticated = Die Freigabe wurde nicht gefunden oder die Verbindung ist nicht authentifiziert: {$path}
error-detail-smb-gen-failure = Es konnte keine Verbindung hergestellt werden. Verbindungen zu einem Server, bei dem es gerade einen Fehler gab, werden möglicherweise eine Zeit lang abgelehnt (geben Sie Anmeldeinformationen an oder warten Sie etwa eine Minute und versuchen Sie es erneut): {$path}
error-detail-smb-other = SMB-Fehler (Win32={$code}): {$path}
error-detail-unexpected-state = Es ist ein unerwarteter interner Zustand aufgetreten ({$detail})
error-detail-location-mismatch = Dieser Ort kann hier nicht verarbeitet werden ({$detail})
error-detail-fs-no-write = Dieser Ort unterstützt kein Schreiben
error-detail-fs-no-read = Dieser Ort unterstützt kein Lesen
error-detail-fs-no-compress = Dieser Ort unterstützt kein Komprimieren
error-detail-fs-no-extract = Dieser Ort unterstützt kein Extrahieren
error-detail-fs-no-links = Dieser Ort unterstützt kein Erstellen von Links
error-detail-fs-no-link-over-folder = An diesem Ort kann ein Ordner nicht durch einen Link ersetzt werden
error-detail-fs-no-permanent-delete = Dieser Ort unterstützt kein endgültiges Löschen
error-detail-fs-no-trash-restore = Dieser Ort unterstützt kein Wiederherstellen aus dem Papierkorb
error-detail-tags-unavailable = Tags sind nicht verfügbar: {$path}
error-detail-service-not-signed-in = {$service} ist nicht eingerichtet oder es ist keine Anmeldung erfolgt
error-detail-archive-provider-missing = Kein Anbieter kann dieses Archiv öffnen: {$path}
error-detail-archive-entry-not-found = Im Archiv nicht gefunden: {$path}
error-detail-archive-invalid-cab = Keine gültige CAB-Datei
error-detail-archive-name-collision = {$name} kann nicht gelesen werden: Namen im Archiv kollidieren nach der Konvertierung
error-detail-archive-unsupported-extension = Nicht unterstützte Erweiterung: {$ext}
error-detail-archive-unknown-extension = Die Erweiterung dieses Archivs wird nicht erkannt
error-detail-archive-damaged = Das Archiv ist beschädigt oder kann nicht gelesen werden ({$detail})
error-detail-archive-source-changed = {$path} wurde während der Archivierung geändert
error-detail-source-replaced-during-retry = Die Datei wurde beim erneuten Versuch durch eine andere ersetzt
error-detail-write-incomplete = Die Daten konnten nicht vollständig geschrieben werden ({$detail})
error-detail-refuse-overwrite = Die vorhandene Datei wurde beibehalten, weil sie nicht gelesen oder gesichert werden konnte: {$path}
error-detail-path-no-parent = Der Pfad hat keinen übergeordneten Ordner
error-detail-path-no-name = Der Pfad hat keinen Dateinamen
error-detail-reparse-not-removed = Dieser Link wird hier nicht entfernt, weil sein Ziel möglicherweise nicht leer ist
error-detail-junction-network = Eine Junction kann nicht auf einen Netzwerkpfad zeigen
error-detail-compress-encrypt-exclusive = Komprimierung und Verschlüsselung können nicht gleichzeitig festgelegt werden
error-detail-recycle-bin-failed = Der Papierkorbvorgang ist fehlgeschlagen: {$message}
error-detail-shell-failed = Der Windows-Shellvorgang ist fehlgeschlagen ({$detail})
error-detail-replace-failed = Die Datei konnte nicht ersetzt werden ({$detail})
error-detail-watch-failed = Der Ordner konnte nicht überwacht werden: {$path} ({$message})
error-detail-name-empty = Der Name ist leer
error-detail-name-forbidden-chars = Der Name enthält Zeichen, die nicht verwendet werden können: {$name}
error-detail-name-control-chars = Der Name enthält Steuerzeichen: {$name}
error-detail-name-trailing = Der Name darf nicht mit einem Leerzeichen oder einem Punkt enden: {$name}
error-detail-name-reserved = Dieser Name ist von Windows reserviert: {$name}
error-detail-folder-path-empty = Der Ordnerpfad ist leer
error-detail-folder-path-control-chars = Der Ordnerpfad enthält Steuerzeichen: {$path}
error-detail-folder-path-slash = Der Ordnerpfad darf keinen Schrägstrich (/) enthalten: {$path}
error-detail-folder-path-component = Ungültiger Teil {$part} im Pfad: {$reason}
error-detail-migemo-no-entries = Das Migemo-Wörterbuch enthält keine Einträge: {$path}
error-detail-migemo-too-large = Das Migemo-Wörterbuch ist zu groß zum Laden (über {$limit} MB): {$path}
error-detail-remote-edit-snapshot-unreadable = Die zurückzuschreibende Kopie konnte nicht erneut gelesen werden
error-detail-upload-cancelled = Das Hochladen wurde abgebrochen
error-detail-upload-interrupted = Das Hochladen wurde unerwartet beendet ({$detail})
error-detail-client-start-failed = Die Verbindung konnte nicht vorbereitet werden ({$detail})
error-detail-server-response-invalid = Der Server hat eine nicht verständliche Antwort zurückgegeben ({$detail})
error-detail-server-operation-failed = Der Server hat einen Fehler gemeldet ({$detail})
error-detail-connection-failed = Die Verbindung ist fehlgeschlagen ({$detail})
error-detail-credentials-rejected = Der Server hat die Anmeldeinformationen abgelehnt. Überprüfen Sie die Eingaben für diese Verbindung ({$detail})
error-detail-proxy-auth-required = Der Proxy zwischen diesem Computer und dem Server erfordert eine Authentifizierung ({$detail})
error-detail-credentials-unusable = Für diese Verbindung sind keine verwendbaren Anmeldeinformationen vorhanden. Bearbeiten Sie die Verbindung und geben Sie sie ein
error-detail-username-required = Der Benutzername ist erforderlich. Geben Sie ihn in den Einstellungen dieser Verbindung ein
error-detail-connect-timeout = Zeitüberschreitung bei der Verbindung mit {$host}. Überprüfen Sie den Hostnamen, den Port und das Netzwerk
error-detail-server-timeout = Der Server hat nicht rechtzeitig geantwortet
error-detail-host-not-resolved = Der Hostname konnte nicht aufgelöst werden: {$host}. Überprüfen Sie die Einstellungen dieser Verbindung
error-detail-tls-failed = Die sichere Verbindung ist fehlgeschlagen. Dem Serverzertifikat wird möglicherweise nicht vertraut ({$detail})
error-detail-private-key-load-failed = Der private Schlüssel konnte nicht geladen werden. Überprüfen Sie die Datei und ihre Passphrase: {$message}
error-detail-ssh-agent-unavailable = Es ist kein SSH-Agent verfügbar. Starten Sie Pageant oder einen anderen SSH-Agent ({$detail})
error-detail-ssh-agent-list-failed = Die Schlüssel konnten nicht vom SSH-Agent gelesen werden: {$message}
error-detail-ssh-agent-empty = Der SSH-Agent enthält keine Schlüssel. Fügen Sie mit ssh-add einen hinzu
error-detail-ssh-agent-sign-failed = Der SSH-Agent konnte nicht mit dem Schlüssel {$name} signieren: {$message}
error-detail-ssh-agent-keys-rejected = Der Server hat alle Schlüssel des SSH-Agents abgelehnt (versucht: {$count})
error-detail-ssh-agent-timeout = Der SSH-Agent hat nicht geantwortet. Überprüfen Sie, ob er ausgeführt wird und entsperrt ist
error-detail-host-key-unknown = Dem Hostschlüssel dieses Servers wird noch nicht vertraut: {$fingerprint}
error-detail-host-key-mismatch = Der Hostschlüssel dieses Servers hat sich geändert, die Verbindung wird möglicherweise abgefangen. Gespeichert: {$stored}. Übermittelt: {$presented}
error-detail-timestamp-out-of-range = Der Server kann dieses Datum und diese Uhrzeit nicht speichern
error-detail-fs-no-set-time = An diesem Ort kann die Änderungszeit nicht geändert werden
error-detail-existence-unconfirmed = Es konnte nicht bestätigt werden, ob {$path} vorhanden ist, weil ein Teil von {$parent} nicht gelesen werden konnte
error-detail-copy-onto-itself = {$path} kann nicht auf sich selbst kopiert oder verschoben werden
error-detail-copy-into-itself = {$path} kann nicht in sich selbst kopiert oder verschoben werden
error-detail-not-a-file = Dieser Ort ist keine Datei und kann daher nicht gelesen werden
error-detail-folder-not-empty = Der Ordner ist nicht leer: {$path}
error-detail-s3-clock-skew = Der Server hat die Anfrage abgelehnt, weil die Uhr dieses Computers falsch geht. Korrigieren Sie die Uhrzeit ({$detail})
error-detail-s3-wrong-region = Der Server hat die Region dieser Verbindung abgelehnt. Überprüfen Sie die Region ({$detail})
error-detail-s3-bucket-elsewhere = Der Bucket befindet sich in einer anderen Region. Überprüfen Sie den Endpunkt und die Region dieser Verbindung ({$detail})
error-detail-s3-object-and-prefix = {$path} ist in S3 sowohl ein Objekt als auch ein Ordner. Benennen Sie eines davon um, bevor Sie es kopieren, verschieben oder löschen
error-detail-s3-no-bucket-ops = Buckets können hier nicht als Elemente erstellt, gelöscht, umbenannt, verschoben oder beschrieben werden. Verwalten Sie sie in der AWS-Konsole oder mit der AWS-CLI
error-detail-seafile-no-library-ops = Bibliotheken können hier nicht erstellt, gelöscht, umbenannt oder verschoben werden. Verwalten Sie sie in der Seafile-Weboberfläche
error-detail-seafile-colon-name = Namen mit einem Doppelpunkt (:) können in Seafile nicht kopiert oder verschoben werden
error-detail-seafile-quota = Das Speicherkontingent von Seafile ist überschritten ({$detail})
error-detail-landed-remains-delete = Das vorhandene Element konnte nicht gelöscht werden, daher verbleibt das übertragene Element als {$name} auf dem Server: {$cause}
error-detail-landed-remains-rename = Das Element konnte nicht wie gewünscht benannt werden, daher verbleibt es als {$name} auf dem Server: {$cause}
error-detail-webdav-redirected = Der Server hat die Anfrage umgeleitet. Überprüfen Sie den abschließenden Schrägstrich bei Ordnern oder die Basis-URL und das Schema dieser Verbindung ({$detail})
error-detail-device-failed = Das Gerät hat den Vorgang nicht abgeschlossen ({$detail})
error-detail-device-item-unreadable = Ein Element auf dem Gerät konnte nicht gelesen werden. Überprüfen Sie, ob das Gerät entsperrt ist ({$detail})
error-detail-running-instance-unreachable = Das bereits ausgeführte NextFiler-Fenster konnte nicht erreicht werden
error-detail-update-check-failed = Die Suche nach Updates ist fehlgeschlagen ({$detail})
error-detail-upload-failed = Das Hochladen ist fehlgeschlagen ({$detail})
error-detail-download-failed = Das Herunterladen ist fehlgeschlagen ({$detail})
error-detail-invalid-timestamp = Dieses Datum und diese Uhrzeit können an diesem Ort nicht festgelegt werden
error-detail-cloud-no-web-url = Dieses Element hat keine Webadresse
error-detail-cloud-not-web-url = Dies ist keine Webadresse: {$url}
error-detail-restore-parent-not-restored = {$name} kann nicht wiederhergestellt werden: Stellen Sie zuerst den übergeordneten Ordner wieder her
error-detail-restore-parent-moved = {$name} kann nicht wiederhergestellt werden: Der ursprüngliche Ordner wurde verschoben
error-detail-restore-failed = {$name} kann nicht wiederhergestellt werden ({$detail})
error-detail-restore-in-progress = Die Wiederherstellung läuft noch; prüfen Sie später erneut: {$path}
error-detail-graph-name-has-slash = {$service} kann ein Element, dessen Name einen Schrägstrich (/) enthält, nicht verarbeiten: {$name}
error-detail-graph-cross-drive = Kopieren oder Verschieben zwischen Laufwerken wird nicht unterstützt
error-detail-graph-no-write-at-root = Im Stammverzeichnis des Laufwerks kann keine Datei geschrieben werden
error-detail-graph-search-needs-term = Geben Sie einen Suchbegriff oder Inhalt ein, nach dem gesucht werden soll
error-detail-graph-drive-not-found = Das Laufwerk wurde nicht gefunden: {$name}
error-detail-token-file-unreadable = Die gespeicherten Anmeldeinformationen konnten nicht gelesen werden. Bitte melden Sie sich erneut an. ({$message})
error-detail-credential-encrypt-failed = Die Anmeldeinformationen konnten nicht verschlüsselt werden: {$message}
error-detail-credential-decrypt-failed = Die gespeicherten Anmeldeinformationen konnten nicht entschlüsselt werden: {$message}
error-detail-mega-credentials-rejected = MEGA hat die E-Mail-Adresse, das Kennwort oder den Zwei-Faktor-Code abgelehnt
error-detail-mega-storage-quota = Das Speicherkontingent von MEGA ist überschritten. Geben Sie Speicherplatz frei oder ändern Sie Ihren Tarif. ({$detail})
error-detail-mega-transfer-quota = Das Übertragungskontingent von MEGA ist überschritten ({$detail})
error-detail-mega-transfer-quota-wait = Das Übertragungskontingent von MEGA ist überschritten. Versuchen Sie es in {$seconds} s erneut. ({$detail})
error-detail-mega-blocked = Die Ressource oder das Konto ist von MEGA gesperrt ({$detail})
error-detail-mega-integrity = Die Daten haben die Integritätsprüfung nicht bestanden ({$detail})
error-detail-mega-proof-of-work = Der von MEGA verlangte Arbeitsnachweis (Proof of Work) konnte nicht abgeschlossen werden. Versuchen Sie es später erneut.
error-detail-mega-node-undecryptable = Dieses Element konnte nicht entschlüsselt werden (Knoten {$node})
error-detail-mega-no-rubbish-bin = Dieses Konto hat keinen Papierkorb
error-detail-mega-landed-rename-failed = Das übertragene Element verbleibt auf dem Server (Knoten {$node}), konnte aber nicht umbenannt werden: {$cause}
error-detail-mega-landed-trash-failed = Das übertragene Element befindet sich auf dem Server, aber die vorhandene Datei (Knoten {$node}) konnte nicht in den Papierkorb verschoben werden: {$cause}
error-detail-path-not-folder = Dies ist kein Ordner: {$path}
error-detail-fs-no-set-attributes = An diesem Ort können Dateiattribute nicht geändert werden
error-detail-name-dots = {$name} kann nicht als Name verwendet werden
error-detail-sign-in-failed = Die Anmeldung ist fehlgeschlagen ({$detail})
error-detail-tenant-id-invalid = Die Microsoft-Mandanten-ID in {$key} ist ungültig. Legen Sie die Mandanten-ID (eine GUID), einen Domänennamen oder common / organizations / consumers fest.
error-detail-not-a-file-write = Dieser Ort ist keine Datei und kann daher nicht beschrieben werden
error-detail-mega-session-invalid = Die gespeicherte MEGA-Sitzung kann nicht verwendet werden. Bitte melden Sie sich erneut an. ({$detail})
confirmation-title = Bestätigung
exit-confirmation-message = Möchten Sie das Programm wirklich beenden?
confirmation-delete-single = „{$name}“ löschen?
confirmation-delete-multiple = { $count ->
    [one] Möchten Sie das folgende Element ({ $count }) wirklich löschen?
   *[other] Möchten Sie die folgenden { $count } Elemente wirklich löschen?
}
confirmation-title-delete-permanent = Endgültig löschen
confirmation-delete-permanent-single = „{$name}“ wird endgültig gelöscht, ohne in den Papierkorb verschoben zu werden. Dies kann nicht rückgängig gemacht werden.
confirmation-delete-permanent-multiple = { $count ->
    [one] Das folgende Element ({ $count }) wird endgültig gelöscht, ohne in den Papierkorb verschoben zu werden. Dies kann nicht rückgängig gemacht werden.
   *[other] Die folgenden { $count } Elemente werden endgültig gelöscht, ohne in den Papierkorb verschoben zu werden. Dies kann nicht rückgängig gemacht werden.
}
confirmation-delete-filtered = { $count ->
    [one] { $count } Datei, die dem gespeicherten Filter „{ $name }“ ({ $query }) entspricht, wird in den Papierkorb verschoben. Ordner selbst werden nicht gelöscht.
   *[other] { $count } Dateien, die dem gespeicherten Filter „{ $name }“ ({ $query }) entsprechen, werden in den Papierkorb verschoben. Ordner selbst werden nicht gelöscht.
}{ $skipped ->
    [0] {""}
   *[other] { " " }Nicht lesbare Ordner oder Links, die nicht berücksichtigt werden: { $skipped }.
}
confirmation-delete-more = …und {$count} weitere
confirmation-overwrite-title = Überschreiben bestätigen
confirmation-overwrite-message =
    „{$name}“ ist am Ziel bereits vorhanden.
    Wählen Sie aus, welche Datei beibehalten werden soll.
confirmation-overwrite-source = Quelle
confirmation-overwrite-dest = Ziel (vorhanden)
confirmation-overwrite-section-named = {$label}: {$name}
confirmation-overwrite-size = Größe: {$value}
confirmation-overwrite-modified = Geändert: {$value}
confirmation-overwrite-marker-newer = neuer
confirmation-overwrite-marker-larger = größer
confirmation-overwrite-marked = {$text} ({$marker})
confirmation-overwrite-apply-to-all = Auf alle verbleibenden Dateien anwenden
confirmation-overwrite-overwrite = Überschreiben(&O)
confirmation-overwrite-skip = Überspringen(&S)
confirmation-overwrite-keep-both = Beide behalten(&b)
label-overwrite-button = Schaltfläche „Überschreiben“
label-skip-button = Schaltfläche „Überspringen“
progress-dialog-title-default = Dateivorgang
progress-dialog-cancelling = Wird abgebrochen...
progress-speed = {$size}/s
progress-eta = noch {$time}
progress-rate-line = {$speed}  {$eta}
duration-hours-minutes = etwa {$hours} Std. {$minutes} Min.
duration-minutes = etwa {$minutes} Min.
duration-minutes-seconds = etwa {$minutes} Min. {$seconds} Sek.
duration-seconds = etwa {$seconds} Sek.
progress-calculating-size = Größe wird berechnet...
progress-collecting-items = Elemente werden gesammelt... ({ $found } gefunden)
progress-checking-tags = Dateien mit Tags werden überprüft... ({ $done } von { $total })
progress-operation-copy = Wird kopiert...
progress-operation-move = Wird verschoben...
progress-operation-masked = {$operation} (Maske {$mask})
progress-operation-lift = Wird hochgezogen...
progress-operation-delete = Wird gelöscht...
progress-operation-delete-permanent = Wird endgültig gelöscht...
progress-operation-filtered-delete-scan = Zu löschende Dateien werden geprüft...
progress-operation-shortcut = Verknüpfung wird erstellt...
progress-operation-link = Link wird erstellt...
progress-operation-unblock = Wird entsperrt...
shortcut-name-suffix = {" "}- Verknüpfung
drag-menu-copy = Hierher kopieren
drag-menu-move = Hierher verschieben
drag-menu-shortcut = Verknüpfungen hier erstellen
drag-menu-cancel = Abbrechen
progress-operation-undo = Wird rückgängig gemacht...
progress-operation-redo = Wird wiederholt...
progress-operation-batch-rename = Dateien werden umbenannt...
progress-operation-create-dir = Ordner wird erstellt...
progress-operation-bulk-create = Dateien werden erstellt...
progress-operation-create-file = Datei wird erstellt...
progress-operation-create-from-template = Wird aus Vorlage erstellt...
progress-operation-paste-as-file = Datei wird aus der Zwischenablage erstellt...
progress-operation-rename = Wird umbenannt...
progress-operation-compress = Wird komprimiert...
progress-operation-extract = Wird extrahiert...
progress-operation-split = Wird geteilt...
progress-operation-join = Wird zusammengefügt...
progress-operation-restore-all = Alles wird wiederhergestellt...
op-target-many = { $name } und { $count } weitere
op-target-to-dest = { $target } → { $dest }
batch-rename-title = Mehrfachumbenennung
batch-rename-preset-label = Voreinstellung:
batch-rename-preset-save = Speichern
batch-rename-preset-delete = Löschen
batch-rename-preset-overwrite-confirm = Eine Voreinstellung mit dem Namen „{ $name }“ ist bereits vorhanden. Möchten Sie sie überschreiben?
batch-rename-preset-delete-confirm = Die Voreinstellung „{ $name }“ löschen?
batch-rename-name-label = Name:
batch-rename-search-label = Suchen:
batch-rename-replace-label = Ersetzen durch:
batch-rename-counter-label = Zähler:
batch-rename-seq-start = Start:
batch-rename-seq-step = Schrittweite:
batch-rename-seq-width = Stellen:
batch-rename-pad-label = Auffüllen:
batch-rename-pad-enable = Zahlen auffüllen
batch-rename-pad-auto = Automatisch (an längste anpassen)
batch-rename-pad-target = Ziel:
batch-rename-pad-target-all = Alle
batch-rename-pad-target-first = Erste
batch-rename-pad-target-last = Letzte
batch-rename-pad-target-nth = N-te
batch-rename-case-label = Umwandeln:
batch-rename-case-none = Unverändert
batch-rename-case-upper = GROSSBUCHSTABEN
batch-rename-case-lower = kleinbuchstaben
batch-rename-case-title = Wortanfänge Groß
batch-rename-include-extension = Dateierweiterung einbeziehen
batch-rename-replace-extension = Dateierweiterung ebenfalls ersetzen
batch-rename-mode-label = Modus:
batch-rename-mode-fixed = Normaler Text(&P)
batch-rename-mode-wildcard = Wildcard(&W)
batch-rename-mode-regex = Regex(&x)
batch-rename-ignore-case = Groß-/Kleinschreibung ignorieren
batch-rename-invalid-pattern = Ungültiges Suchmuster: {$detail}
batch-rename-col-old = Aktueller Name
batch-rename-col-new = Neuer Name
batch-rename-col-status = Status
batch-rename-status-ok = Umbenennen
batch-rename-status-unchanged = Keine Änderung
batch-rename-status-duplicate = Doppelter Name
batch-rename-status-exists = Bereits vorhanden
batch-rename-status-invalid = Ungültiger Name
batch-rename-status-pending = Wird geladen…
batch-rename-status-missing = Kein Wert (übersprungen)
batch-rename-summary = { $conflicts ->
    [one] {$changed} umzubenennen, {$conflicts} Konflikt
   *[other] {$changed} umzubenennen, {$conflicts} Konflikte
}
batch-rename-summary-with-skipped = { $conflicts ->
    [one] {$changed} umzubenennen, {$skipped} übersprungen, {$conflicts} Konflikt
   *[other] {$changed} umzubenennen, {$skipped} übersprungen, {$conflicts} Konflikte
}
batch-rename-summary-loading = Wird geladen…
batch-rename-invalid-date-format = Ungültiges Datumsformat: {$format}
batch-rename-invalid-token = Ungültiger Platzhalter: {$token}
batch-rename-insert-metadata = Makros(&M)...
batch-rename-insert-metadata-name = Makros(&N)...
batch-rename-token-name = Originalname
batch-rename-token-name-part = Teil des Originalnamens (Zeichen 1–8)
batch-rename-token-ext = Erweiterung
batch-rename-token-counter = Zähler
batch-rename-token-counter-hex = Zähler (hex)
batch-rename-token-taken = Aufnahmedatum
batch-rename-token-taken-ymdhm = Aufnahmedatum (J-M-T_HHMM)
batch-rename-token-width = Breite
batch-rename-token-height = Höhe
batch-rename-token-title = Titel
batch-rename-token-artist = Interpret
batch-rename-token-album = Album
batch-rename-token-pages = Seiten
batch-rename-token-created = Erstellungsdatum
batch-rename-token-created-ymd = Erstellungsdatum (J-M-T)
batch-rename-token-modified = Änderungsdatum
batch-rename-token-modified-ymd = Änderungsdatum (J-M-T)
batch-rename-token-parent = Name des übergeordneten Ordners
batch-rename-token-grandparent = Name des Ordners darüber
batch-rename-execute = Umbenennen(&R)
batch-rename-cancel = Abbrechen
progress-remaining-jobs = {" "}({$count} in Warteschlange)
progress-operation-verifying = { $operation } (Überprüfung)
progress-operation-apply-viewprops = Ansichtseinstellungen werden angewendet…
apply-viewprops-progress = { $count ->
    [one] { $count } Ordner wird verarbeitet…
   *[other] { $count } Ordner werden verarbeitet…
}
unblock-progress-collecting = Ziele werden gesammelt... ({$count})
menu-view-apply-viewprops = Ansichtseinstellungen auf alle Unterordner anwenden(&S)
confirm-apply-viewprops-title = Ansichtseinstellungen auf Unterordner anwenden
confirm-apply-viewprops-message = Die aktuellen Ansichtseinstellungen (Ansichtsmodus, Sortierung, Spalten, ausgeblendete Dateien) auf jeden Unterordner dieses Ordners anwenden? Die individuellen Einstellungen der einzelnen Unterordner werden überschrieben.
confirm-unblock-title = Entsperren
confirm-unblock-message = { $count ->
    [one] Die Markierung „Mark of the Web“ (Zone.Identifier) von { $count } ausgewählten Element entfernen? Ordner werden rekursiv verarbeitet: Jede Datei und jeder Unterordner darin wird ebenfalls entsperrt (Junctions und symbolische Links werden nicht verfolgt).
   *[other] Die Markierung „Mark of the Web“ (Zone.Identifier) von { $count } ausgewählten Elementen entfernen? Ordner werden rekursiv verarbeitet: Jede Datei und jeder Unterordner darin wird ebenfalls entsperrt (Junctions und symbolische Links werden nicht verfolgt).
}
confirm-edit-many-title = Mehrere Dateien bearbeiten
confirm-edit-many-message = { $count ->
    [one] { $count } Datei im Editor öffnen?
   *[other] { $count } Dateien im Editor öffnen?
}
confirm-remote-edit-upload-title = Änderungen hochladen
confirm-remote-edit-upload-message = Die Änderungen an „{ $name }“ nach { $location } hochladen und die Datei dabei überschreiben?
confirm-remote-edit-upload-message-here = Die Änderungen an „{ $name }“ an den ursprünglichen Speicherort hochladen und die Datei dabei überschreiben?
confirm-user-command-many-title = Befehl wiederholt ausführen
confirm-user-command-many-message = { $count ->
    [one] { $count } Prozess starten?
   *[other] { $count } Prozesse starten?
}
menu-view-reset-props = Ansichtseinstellungen für diesen Ordner zurücksetzen(&D)
toast-view-props-reset = Die Ansichtseinstellungen für diesen Ordner wurden auf den Standard zurückgesetzt
toast-view-props-none = Dieser Ordner hat keine eigenen Ansichtseinstellungen
toast-view-props-reset-failed = Die Ansichtseinstellungen konnten nicht zurückgesetzt werden (die Konfiguration konnte nicht gespeichert werden)
error-title-with-op = {$opname} - Fehler
op-unknown = Vorgang({$op_type})
error-dialog-show-failed = Das Dialogfeld konnte nicht angezeigt werden: {$message}
error-property-change-title = Fehler beim Ändern der Eigenschaften
error-failed-to-create = {$name} konnte nicht erstellt werden: {$message}
error-get-module-handle-failed = GetModuleHandleW fehlgeschlagen: {$message}
error-load-cursor-failed = LoadCursorW fehlgeschlagen: {$message}
error-load-icon-failed = LoadIconW fehlgeschlagen: {$message}
error-create-window-failed = CreateWindowExW fehlgeschlagen: {$message}
label-ok-button = Schaltfläche „OK“
label-cancel-button = Schaltfläche „Abbrechen“
label-edit-control = Bearbeitungssteuerelement
label-datetime-picker = Datums- und Uhrzeitauswahl
label-checkbox = Kontrollkästchen
status-search = Suche: {$query}
status-search-tagged = Suche [{$tags}]: {$query}
status-search-tag-substring = Teilzeichenfolge
status-search-tag-marked = nur Markierte
status-search-tag-separator = {", "}
file-size-dir = <DIR>
label-col-name = Name
label-col-size = Größe
label-col-type = Typ
label-col-modified = Geändert
label-col-created = Erstellt
label-col-status = Status
label-col-zone = Zone
label-col-tags = Tags
label-col-date-taken = Aufnahmedatum
label-col-dimensions = Abmessungen
label-col-title = Titel
label-col-artist = Interpret
label-col-album = Album
label-col-pages = Seiten
label-col-location = Speicherort
sync-status-online-only = Bei Verbindung verfügbar
sync-status-available = Auf diesem Gerät verfügbar
sync-status-always-available = Immer auf diesem Gerät verfügbar
sync-status-pending = Synchronisierung ausstehend
sync-status-excluded = Ausgeschlossen (wird nicht synchronisiert)
zone-local-machine = Lokaler Computer
zone-intranet = Lokales Intranet
zone-trusted = Vertrauenswürdige Sites
zone-internet = Internet
zone-restricted = Eingeschränkte Sites
zone-unknown = Unbekannte Zone
gesture-tip-command = Befehl
gesture-tip-unassigned = (Nicht zugewiesen)
overlay-tip-label = Status
overlay-state-modified = Geändert
overlay-state-added = Hinzugefügt
overlay-state-removed = Entfernt
overlay-state-conflict = Konflikt
overlay-state-untracked = Nicht verfolgt
error-serialize-failed = Die Daten konnten nicht serialisiert werden.
error-mutex-poison-history = Die gemeinsam genutzten Verlaufsdaten (Mutex) sind vergiftet.
error-mutex-poison-registered = Die gemeinsam genutzten Lesezeichendaten (Mutex) sind vergiftet.
ipc-forward-failed-title = NextFiler
ipc-forward-failed-message = Die Anforderung konnte nicht an die laufende NextFiler-Instanz gesendet werden.

# #3418: window title when the user data folder is overridden (shows the folder).
window-title-separate-user-data = { $app } — Benutzerdaten: { $path }
# #3418: a second launch of the same executable folder on another user data folder stops.
exe-folder-in-use-message = Ein NextFiler aus diesem Ordner läuft bereits mit einem anderen Benutzerdatenordner. Schließen Sie ihn zuerst, oder starten Sie diesen aus einer Kopie von NextFiler in einem anderen Ordner.
error-sp-login-title = SharePoint-Anmeldefehler
error-odp-login-title = OneDrive-Personal-Anmeldefehler
status-odp-connected = OneDrive (Personal): {$user}
status-odp-connected-anonymous = OneDrive (Personal): Verbunden
error-gd-login-title = Google-Drive-Anmeldefehler
status-gd-connected = Google Drive: {$user}
status-gd-connected-anonymous = Google Drive: Verbunden
error-dropbox-login-title = Dropbox-Anmeldefehler
status-dropbox-connected = Dropbox: {$user}
status-dropbox-connected-anonymous = Dropbox: Verbunden
error-box-login-title = Box-Anmeldefehler
error-pcloud-login-title = pCloud-Anmeldefehler
status-box-connected = Box: {$user}
status-box-connected-anonymous = Box: Verbunden
status-pcloud-connected = pCloud: {$user}
status-pcloud-connected-anonymous = pCloud: Verbunden
menu-smb-connect = Mit SMB-Freigabe verbinden(&S)...
smb-connect-dialog-title = Mit SMB-Freigabe verbinden
smb-connect-dialog-server = Server:
smb-connect-dialog-share = Freigabe:
smb-connect-dialog-use-credentials = Anmeldeinformationen angeben
smb-connect-dialog-username = Benutzername:
smb-connect-dialog-password = Kennwort:
smb-connect-dialog-domain = Domäne:
smb-connect-dialog-save-credentials = Anmeldeinformationen speichern
smb-connect-dialog-connect = Verbinden
smb-connect-dialog-error-empty-server = Bitte geben Sie einen Servernamen ein
smb-connect-dialog-error-empty-share = Bitte geben Sie einen Freigabenamen ein
smb-connect-dialog-error-empty-username = Bitte geben Sie einen Benutzernamen ein
smb-connect-dialog-error-empty-password = Bitte geben Sie ein Kennwort ein
smb-connect-dialog-error-connect-failed = Verbindung fehlgeschlagen: { $message }
sftp-connect-dialog-title = Mit SFTP-Server verbinden
sftp-connect-dialog-host = Host:
sftp-connect-dialog-port = Port:
sftp-connect-dialog-user = Benutzername:
sftp-connect-dialog-auth-method = Authentifizierung:
sftp-connect-dialog-auth-password = Kennwort
sftp-connect-dialog-auth-key = Datei mit privatem Schlüssel
sftp-connect-dialog-auth-agent = SSH-Agent
sftp-connect-dialog-password = Kennwort:
sftp-connect-dialog-key-file = Privater Schlüssel:
sftp-connect-dialog-passphrase = Passphrase:
sftp-connect-dialog-save-credentials = Anmeldeinformationen speichern
sftp-connect-dialog-connect = Verbinden
sftp-connect-dialog-error-empty-host = Bitte geben Sie einen Hostnamen ein
sftp-connect-dialog-error-invalid-port = Bitte geben Sie eine gültige Portnummer ein (1–65535)
sftp-connect-dialog-error-empty-user = Bitte geben Sie einen Benutzernamen ein
sftp-connect-dialog-error-empty-password = Bitte geben Sie ein Kennwort ein
sftp-connect-dialog-error-empty-key = Bitte wählen Sie eine Datei mit privatem Schlüssel aus
menu-sftp-connect = Mit SFTP-Server verbinden(&F)...
sftp-tofu-title = SFTP-Hostschlüssel überprüfen
sftp-tofu-unknown-host = Die Echtheit des Hosts „{ $host }“ kann nicht festgestellt werden.
    Schlüsselfingerabdruck: { $fingerprint }
    Möchten Sie die Verbindung wirklich fortsetzen?
sftp-tofu-mismatch = WARNUNG: Der Hostschlüssel für „{ $host }“ hat sich geändert!
    Dies könnte auf einen Man-in-the-Middle-Angriff hindeuten.
    Gespeichert: { $stored }
    Vorgelegt:   { $fingerprint }
    Möchten Sie dem neuen Schlüssel vertrauen und fortfahren?
tofu-trust-store-preserved = Hinweis: Die gespeicherten Vertrauensdatensätze konnten nicht gelesen werden und wurden beiseitegelegt. Ein nur dort erfasster Server wird als neu behandelt. Wenn Sie diesem Server schon früher vertraut haben, kann daher ein geänderter Schlüssel nicht erkannt werden.
    Beiseitegelegte Datei: { $path }
    Dieser Hinweis bleibt bestehen, bis diese Datei gelöscht wird.
tofu-trust-store-not-writable = Hinweis: Die gespeicherten Vertrauensdatensätze konnten nicht gelesen werden, daher wird in dieser Sitzung jeder Server als neu behandelt. Wenn Sie diesem Server schon früher vertraut haben, kann ein geänderter Schlüssel nicht erkannt werden.
    Die Datei wurde nicht verändert, und das Vertrauen in diesen Server wird in dieser Sitzung nicht gespeichert.
tofu-host-key-not-saved = Der Hostschlüssel konnte nicht gespeichert werden: { $message }

    Ihm wird nur für diese Sitzung vertraut. Nach einem Neustart von NextFiler werden Sie erneut aufgefordert, ihn zu überprüfen.
tofu-cert-not-saved = Das Zertifikat konnte nicht gespeichert werden: { $message }

    Ihm wird nur für diese Sitzung vertraut. Nach einem Neustart von NextFiler werden Sie erneut aufgefordert, es zu überprüfen.
tofu-cert-accepted-by-windows-not-saved = Das Zertifikat konnte nicht aufgezeichnet werden: { $message }

    Windows überprüft dieses Zertifikat, daher können Sie auch ohne Eintrag eine Verbindung herstellen. Dieser Fingerabdruck wird nur für diese Sitzung beibehalten und nach einem Neustart von NextFiler nicht für Vergleiche verwendet.
tofu-cert-self-signed = selbstsigniert
tofu-cert-name-unknown = (unbekannt)
sftp-connect-error-title = SFTP-Verbindungsfehler
sftp-connect-error-failed = Verbindung fehlgeschlagen: { $message }
webdav-connect-dialog-title = Mit WebDAV-Server verbinden
webdav-connect-dialog-host = Host:
webdav-connect-dialog-port = Port:
webdav-connect-dialog-path = Basispfad:
webdav-connect-dialog-user = Benutzername:
webdav-connect-dialog-password = Kennwort:
webdav-connect-dialog-anonymous = Ohne Anmeldeinformationen verbinden
webdav-connect-dialog-use-tls = HTTPS verwenden (empfohlen)
webdav-connect-dialog-plain-warning = ⚠ Einfaches HTTP ist nicht verschlüsselt
webdav-connect-dialog-save-credentials = Anmeldeinformationen speichern
webdav-connect-dialog-connect = Verbinden
webdav-connect-dialog-error-empty-host = Bitte geben Sie einen Hostnamen ein
webdav-connect-dialog-error-invalid-port = Bitte geben Sie eine gültige Portnummer ein (1–65535)
webdav-connect-dialog-error-empty-user = Bitte geben Sie einen Benutzernamen ein (oder verbinden Sie ohne Anmeldeinformationen)
webdav-connect-dialog-error-empty-password = Bitte geben Sie ein Kennwort ein
menu-webdav-connect = Mit WebDAV-Server verbinden(&W)...
webdav-tofu-title = WebDAV-Serverzertifikat überprüfen
webdav-tofu-unknown-cert = Windows kann das Zertifikat des Servers „{ $host }“ für diesen Hostnamen nicht überprüfen, und es ist noch nicht als vertrauenswürdig eingestuft.
    Antragsteller: { $subject }
    Aussteller: { $issuer }
    Zertifikatfingerabdruck: { $fingerprint }
    Möchten Sie diesem Zertifikat vertrauen und die Verbindung fortsetzen?
webdav-tofu-mismatch = WARNUNG: Das Zertifikat des Servers „{ $host }“ hat sich geändert!
    Dies könnte auf einen Man-in-the-Middle-Angriff hindeuten. Windows kann das neue Zertifikat für diesen Hostnamen nicht überprüfen.
    Antragsteller: { $subject }
    Aussteller: { $issuer }
    Gespeichert: { $stored }
    Vorgelegt:   { $fingerprint }
    Möchten Sie dem neuen Zertifikat vertrauen und fortfahren?
webdav-connect-error-title = WebDAV-Verbindungsfehler
webdav-connect-error-failed = Verbindung fehlgeschlagen: { $message }
ftp-connect-dialog-title = Mit FTP-Server verbinden
ftp-connect-dialog-host = Host:
ftp-connect-dialog-port = Port:
ftp-connect-dialog-user = Benutzername:
ftp-connect-dialog-password = Kennwort:
ftp-connect-dialog-anonymous = Anonyme Verbindung
ftp-connect-dialog-use-tls = FTPS (TLS) verwenden (empfohlen)
ftp-connect-dialog-plain-warning = ⚠ Einfaches FTP ist nicht verschlüsselt
ftp-connect-dialog-save-credentials = Anmeldeinformationen speichern
ftp-connect-dialog-connect = Verbinden
ftp-connect-dialog-error-empty-host = Bitte geben Sie einen Hostnamen ein
ftp-connect-dialog-error-invalid-port = Bitte geben Sie eine gültige Portnummer ein (1–65535)
ftp-connect-dialog-error-empty-user = Bitte geben Sie einen Benutzernamen ein (oder wählen Sie die anonyme Verbindung)
ftp-connect-dialog-error-empty-password = Bitte geben Sie ein Kennwort ein
menu-ftp-connect = Mit FTP-Server verbinden(&T)...
ftp-tofu-title = FTPS-Serverzertifikat überprüfen
ftp-tofu-unknown-cert = Windows kann das Zertifikat des Servers „{ $host }“ für diesen Hostnamen nicht überprüfen, und es ist noch nicht als vertrauenswürdig eingestuft.
    Antragsteller: { $subject }
    Aussteller: { $issuer }
    Zertifikatfingerabdruck: { $fingerprint }
    Möchten Sie diesem Zertifikat vertrauen und die Verbindung fortsetzen?
ftp-tofu-mismatch = WARNUNG: Das Zertifikat des Servers „{ $host }“ hat sich geändert!
    Dies könnte auf einen Man-in-the-Middle-Angriff hindeuten. Windows kann das neue Zertifikat für diesen Hostnamen nicht überprüfen.
    Antragsteller: { $subject }
    Aussteller: { $issuer }
    Gespeichert: { $stored }
    Vorgelegt:   { $fingerprint }
    Möchten Sie dem neuen Zertifikat vertrauen und fortfahren?
ftp-connect-error-title = FTP-Verbindungsfehler
ftp-connect-error-failed = Verbindung fehlgeschlagen: { $message }
menu-smb-connections = SMB-Verbindungen verwalten(&A)...
smb-connections-dialog-title = SMB-Freigaben verwalten
smb-connections-dialog-col-server = Server
smb-connections-dialog-col-share = Freigabe
smb-connections-dialog-col-status = Status
smb-connections-dialog-status-connected = Verbunden
smb-connections-dialog-status-disconnected = Getrennt
smb-connections-dialog-btn-new = Neue Verbindung...
smb-connections-dialog-btn-reconnect = Erneut verbinden
smb-connections-dialog-btn-remove = Trennen && Entfernen
smb-connections-dialog-error-reconnect-failed = Erneutes Verbinden fehlgeschlagen: { $message }
smb-connections-dialog-error-remove-failed = Entfernen fehlgeschlagen: { $message }
unc-path-missing-share-title = Ungültiger Pfad
unc-path-missing-share = Bitte geben Sie einen Freigabenamen an (z. B. \\server\share)
unc-connect-failed = SMB-Verbindung fehlgeschlagen: { $message }
dialog-settings-title = Einstellungen
settings-apply = Übernehmen
settings-apply-failed = Die Einstellungen konnten nicht gespeichert werden: {$message}
dialog-settings-category-general = Allgemein
dialog-settings-category-language = Sprache
dialog-settings-category-view = Ansicht
dialog-settings-category-filter = Filter
dialog-settings-category-find = Suche
dialog-settings-category-movement = Navigation
dialog-settings-category-mark = Markierungen
dialog-settings-category-jobs = Aufträge
dialog-settings-category-external-apps = Externe Apps
dialog-settings-category-customize = Anpassen
dialog-settings-category-layout = Layout
dialog-settings-category-list = Dateiliste
dialog-settings-category-appearance = Darstellung
dialog-settings-category-theme = Design
dialog-settings-category-font = Schriftart
dialog-settings-category-bookmarks = Lesezeichen
dialog-settings-category-google-drive = Google Drive
settings-google-drive-description = Registrieren Sie client_id / client_secret eines OAuth-Clients für Desktop-Apps, der in Ihrem eigenen Google-Cloud-Projekt ausgestellt wurde.
settings-google-drive-client-id-label = client_id
settings-google-drive-client-secret-label = client_secret
settings-google-drive-export-description = Google Docs und verwandte Dateitypen existieren nur in Drive. Beim Kopieren an andere Orte werden sie daher in das hier gewählte Format konvertiert. CSV / TSV exportieren nur das erste Tabellenblatt.
settings-google-drive-export-document-label = Dokumente
settings-google-drive-export-spreadsheet-label = Tabellen
settings-google-drive-export-presentation-label = Präsentationen
settings-google-drive-export-drawing-label = Zeichnungen
dialog-settings-category-box = Box
settings-box-description = Registrieren Sie client_id / client_secret einer OAuth-2.0-App, die in Ihrer eigenen Box Developer Console erstellt wurde. Fügen Sie http://localhost:48485 als Umleitungs-URI hinzu (der Port muss genau übereinstimmen).
settings-box-client-id-label = client_id
settings-box-client-secret-label = client_secret
dialog-settings-category-cloud = Netzwerk
dialog-settings-category-cloud-general = Dienste
settings-cloud-description = Aktivieren oder deaktivieren Sie jeden Cloud-Dienst. Deaktivierte Dienste werden in der Baumansicht im linken Bereich ausgeblendet.
settings-language-label = Sprache
language-self-name = Deutsch
settings-display-dual-pane = Zweibereichsansicht
settings-display-tree-view = Baumansicht
settings-display-tree-sections = Im Ordnerbaum angezeigte Bereiche
settings-display-toolbar = Symbolleiste anzeigen
settings-display-status-bar = Statusleiste anzeigen
settings-display-dim-inactive-pane = Inaktiven Bereich abdunkeln
settings-display-alternating-rows = Jede zweite Zeile in der Detailansicht schattieren
settings-display-natural-sort = Zahlen in Dateinamen numerisch vergleichen (natürliche Reihenfolge)
settings-display-filter-clear-on-go-up = „Nach oben“ löscht zuerst den Schnellfilter
settings-display-auto-fit-columns = Alle Spalten in der Detailansicht immer an ihren Inhalt anpassen
settings-display-auto-hide-columns = Spalten mit niedrigerer Priorität automatisch ausblenden, wenn der Bereich zu schmal ist
settings-display-preview-advance-across-folders = Vorschau im nächsten Ordner fortsetzen
settings-display-preview-slideshow-interval = Diashow-Intervall in Sekunden (Standard { $default }; leer lässt den Standard gelten)
dialog-settings-category-preview = Vorschau
settings-preview-excludes-desc = Muster für Dateien, die beim Auswählen nicht automatisch geladen werden (eines pro Zeile). „\\*“ steht für alles im Netzwerk, „L:\*“ für ein ganzes Laufwerk, „*.pdf“ für jede Datei mit dieser Erweiterung. Ein Muster mit Trennzeichen oder „:“ passt auf einen Speicherort, andernfalls auf einen Namen.
dialog-settings-category-editor = Editor
settings-editor-description = Wählen Sie den Editor, mit dem die Taste E Dateien öffnet. Lassen Sie das Feld leer, um der Windows-Dateizuordnung (dem Verb „edit“) zu folgen. Nach dem Pfad der ausführbaren Datei können Sie Argumente angeben (der Pfad der zu öffnenden Datei wird automatisch angehängt).
settings-editor-command-label = Editor
settings-editor-browse = Durchsuchen...
settings-editor-browse-title = Editor auswählen
settings-editor-multiple-label = Verhalten, wenn mehrere Elemente markiert sind (für die gemeinsame Übergabe ist ein ausdrücklich angegebener Editor erforderlich)
settings-editor-multiple-focused = Nur das Element unter dem Cursor öffnen
settings-editor-multiple-together = Alle markierten Elemente in einem Start öffnen
settings-editor-multiple-separate = Alle markierten Elemente öffnen, jeweils mit eigenem Start
settings-editor-threshold-label = Ab dieser Dateianzahl nachfragen (Standard { $default }; 0 fragt nie nach)
dialog-settings-category-open = Öffnen mit
settings-open-description = Wählen Sie je Dateinamenmuster die Anwendung, die beim Öffnen einer Datei mit Enter, per Doppelklick oder mit der Taste X verwendet wird. Windows-Dateizuordnungen bleiben unverändert: Eine Regel hier gilt nur, wenn sie zutrifft. Nach dem Pfad der ausführbaren Datei können Argumente folgen (der Pfad der zu öffnenden Datei wird automatisch angehängt).
settings-open-rules-label = Regeln je Name (von oben nach unten geprüft; die erste passende Zeile gilt, bei einer Zeile mit zwei oder mehr Anwendungen wird nachgefragt, welche verwendet werden soll, und alles ohne Treffer wird mit der Windows-Dateizuordnung geöffnet)
dialog-settings-category-viewer = Betrachter
settings-viewer-description = Registrieren Sie die reine Anzeigeanwendung, mit der die Taste V die ausgewählte Datei öffnet. Nach dem Pfad der ausführbaren Datei können Argumente folgen (der Pfad der zu öffnenden Datei wird automatisch angehängt).
settings-viewer-rules-label = Regeln je Erweiterung (von oben nach unten geprüft; die erste passende Zeile gilt, bei einer Zeile mit zwei oder mehr Anwendungen wird nachgefragt, welche verwendet werden soll)
settings-viewer-rules-unset = (nicht festgelegt)
settings-viewer-command-label = Betrachteranwendung, wenn keine Regel zutrifft
settings-viewer-browse = Durchsuchen...
settings-viewer-browse-title = Betrachteranwendung auswählen
dialog-settings-category-diff = Vergleichstool
settings-diff-description = Wählen Sie das externe Tool, an das „Mit Vergleichstool vergleichen“ zwei Dateien (oder Ordner) übergibt. Nach dem Pfad der ausführbaren Datei können Sie Argumente angeben (die beiden zu vergleichenden Pfade werden automatisch angehängt, zuerst links, dann rechts).
settings-diff-command = Befehl des Vergleichstools
settings-diff-browse = Durchsuchen...
settings-diff-browse-title = Vergleichstool auswählen
settings-diff-hint = Wenn leer, wird WinMerge automatisch erkannt.
settings-diff-detected = Erkannt: { $path }
settings-diff-not-detected = Erkannt: nicht gefunden
settings-executable-browse-filter-exe = Ausführbare Dateien
settings-executable-browse-filter-all = Alle Dateien
dialog-settings-category-user-commands = Benutzerbefehle
settings-user-commands-description = Registrieren Sie externe Befehle, die im Benutzerbefehls-Launcher aufgelistet werden. Die Reihenfolge hier ist die Reihenfolge im Launcher. Sie können auch in Kontextmenüs erscheinen.
settings-user-commands-threshold-label = Ab dieser Anzahl von Starts nachfragen (Standard { $default }; 0 fragt nie nach)
settings-user-commands-btn-add = Hinzufügen...
settings-user-commands-btn-edit = Bearbeiten...
settings-user-commands-unnamed = (unbenannt)
dialog-settings-category-keybindings = Tastenbelegung
dialog-settings-category-advanced = Erweitert
dialog-settings-category-config-list = Alle Einstellungen
settings-keybindings-filter = Filter:
settings-keybindings-col-command = Befehl
settings-keybindings-col-keys = Tasten
settings-keybindings-col-default = Standard
settings-keybindings-keys-of = Tasten für „{ $name }“
settings-keybindings-btn-add = Hinzufügen...
settings-keybindings-btn-remove = Entfernen
settings-keybindings-btn-reset = Zurücksetzen
settings-keybindings-btn-reset-all = Alle zurücksetzen
settings-keybindings-note = Änderungen werden wirksam, sobald Sie auf OK klicken. Ein Neustart ist nicht nötig.
settings-keybindings-scope-list = (nur Liste)
settings-keybindings-scope-tree = (nur Baumansicht)
dialog-settings-category-command-bar = Befehlsleiste
settings-command-bar-filter = Suche:
settings-command-bar-btn-add-primary = Zur Leiste hinzufügen
settings-command-bar-btn-add-overflow = Zum Menü „…“ hinzufügen
settings-command-bar-layout = Reihenfolge (unterhalb der Trennlinie: Menü „…“):
settings-command-bar-btn-up = Nach oben
settings-command-bar-btn-down = Nach unten
settings-command-bar-btn-remove = Entfernen
settings-command-bar-btn-separator = Trennlinie einfügen
settings-command-bar-btn-reset = Auf Standard zurücksetzen
settings-command-bar-note = Änderungen werden wirksam, sobald Sie auf OK klicken. Ein Neustart ist nicht nötig.
settings-command-bar-boundary-row = ▼ Darunter: Menü „…“ ▼
settings-command-bar-separator-row = ──── Trennlinie ────
settings-config-list-filter = Filter:
settings-config-list-col-key = Schlüssel
settings-config-list-col-value = Wert
settings-config-list-col-state = Status
settings-config-list-btn-apply = Festlegen
settings-config-list-btn-reset = Auf Standard zurücksetzen
settings-config-list-btn-open = Seite öffnen
settings-config-list-state-default = Standard
settings-config-list-state-set = Festgelegt
settings-config-list-state-edited = Bearbeitet
settings-config-list-default = (Standard: { $value })
settings-config-list-unset = (nicht festgelegt)
settings-config-list-count = { $count ->
    [one] { $count } Element
   *[other] { $count } Elemente
}
settings-config-list-kind-bool = Typ: boolescher Wert (true / false)
settings-config-list-kind-int = Typ: Ganzzahl ({ $min } bis { $max })
settings-config-list-kind-str = Typ: Zeichenfolge
settings-config-list-kind-enum = Auswahl: { $values }
settings-config-list-kind-literal = Typ: TOML-Wert (z. B. ["a", "b"])
settings-config-list-kind-table = Typ: Array von Tabellen
settings-config-list-hint-owner = Dieser Schlüssel wird im Bereich „{ $category }“ bearbeitet.
settings-config-list-hint-table = Dieser Schlüssel wird in einem eigenen Fenster bearbeitet.
settings-config-list-reject-number = Geben Sie eine ganze Zahl ein.
settings-config-list-reject-range = Geben Sie einen Wert von { $min } bis { $max } ein.
settings-config-list-reject-candidate = Keine der verfügbaren Optionen.
settings-config-list-reject-read-only = Dieser Schlüssel kann hier nicht bearbeitet werden.
settings-config-list-reject-literal = Kein gültiger TOML-Wert: { $reason }
settings-config-list-reject-invalid = Dieser Wert wurde nicht akzeptiert: { $reason }
settings-config-list-reject-dropped = Der Wert wurde beim erneuten Einlesen der Einstellungen verworfen.
settings-config-list-reject-ignored = Dieser Wert ist ungültig und fällt auf das Standardverhalten zurück.
keybinding-edit-title = Taste zuweisen
keybinding-edit-command = Befehl: { $name }
keybinding-edit-first = Erste Taste:
keybinding-edit-second = Zweite Taste (optional):
keybinding-edit-clear = Löschen
keybinding-edit-scope = Gilt in:
keybinding-scope-both = Liste und Baumansicht
keybinding-scope-list-only = Nur in der Liste
keybinding-scope-tree-only = Nur in der Baumansicht
keybinding-scope-list-intrinsic = Liste (Befehl nur für die Liste)
keybinding-scope-tree-intrinsic = Baumansicht (Befehl nur für die Baumansicht)
keybinding-edit-prompt = Drücken Sie die zuzuweisende Taste. Fügen Sie eine zweite Taste hinzu, um eine Folge aus zwei Tasten zu erstellen.
keybinding-edit-reserved = Diese Taste kann nicht zugewiesen werden. Sie ist für die inkrementelle Suche, Eingabemodi oder Fensterbefehle reserviert.
keybinding-edit-escape-second = Esc kann nicht die zweite Taste sein. Es bricht eine Folge aus zwei Tasten ab.
keybinding-edit-unsupported = Diese Taste kann nicht zugewiesen werden.
keybinding-edit-replaces = Derzeit zugewiesen an { $names }. Klicken Sie auf OK, um die Zuweisung zu ersetzen.
keybinding-edit-replaces-item = { $name } ({ $keys })
keybinding-edit-replaces-separator = { ", " }
keybinding-edit-already = Diese Taste ist diesem Befehl bereits zugewiesen.
keybinding-edit-free = Diese Taste ist frei. Klicken Sie auf OK, um sie zuzuweisen.
launch-rule-edit-title-add = Regel hinzufügen
launch-rule-edit-title-edit = Regel bearbeiten
launch-rule-edit-label-patterns = Zu erkennende Dateinamen
launch-rule-edit-label-command = Zu startende Anwendungen (eine pro Zeile)
launch-rule-edit-browse-title = Anwendung für diese Regel auswählen
launch-rule-edit-error-required = Sowohl die Dateinamen als auch die Anwendung sind erforderlich
launch-rule-edit-hint-example = Beispiel: *.log;*.txt
launch-rule-edit-hint-mask = Muster mit * oder ? sind Masken, die mit dem gesamten Dateinamen abgeglichen werden; mehrere Muster trennen Sie mit Semikolons.
launch-rule-edit-hint-substring = Ohne diese Zeichen passen Muster an beliebiger Stelle, Semikolons eingeschlossen; m/…/ ist ein regulärer Ausdruck, wie beim Schnellfilter.
launch-rule-edit-hint-multiple = Schreiben Sie eine Anwendung pro Zeile. Bei zwei oder mehr fragt ein Menü, mit welcher die Datei geöffnet werden soll.
user-command-edit-title-add = Benutzerbefehl hinzufügen
user-command-edit-title-edit = Benutzerbefehl bearbeiten
user-command-edit-label-name = Anzeigename
user-command-edit-label-alias = Alias (optional; das englische Wort für Befehlspalette und Tastenbelegung)
user-command-edit-label-program = Ausführbare Datei
user-command-edit-label-steps = Schritte (Namen integrierter Befehle, durch Leerzeichen getrennt; anstelle eines Programms)
user-command-edit-label-args = Argumente (Makros verfügbar)
user-command-edit-label-workdir = Arbeitsverzeichnis (optional)
user-command-edit-label-patterns = Nur für diese Dateinamen anzeigen (optional, z. B. *.png;*.jpg)
user-command-edit-label-when = Nur anzeigen, wenn die Elemente passen (optional, z. B. type:image size:<10MB)
user-command-edit-dropped-tokens = Diese Bedingungen können nicht verwendet werden, um einen externen Befehl ein- oder auszublenden, und werden ignoriert: { $tokens }. (Bedingungen, die Dateiinhalte lesen oder Unterordner durchlaufen müssen, Bedingungen mit Bezug auf Tags und Bedingungen, die den Suchbereich festlegen (in: / exclude:), sind nicht verfügbar.) Trotzdem speichern?
user-command-edit-unreadable-tokens = Die Anzeigebedingung enthält einen Wert, der nicht gelesen werden kann: { $tokens }. Bitte korrigieren Sie ihn (z. B. size:<10MB / after:2026-01-01 / type:image)
user-command-edit-label-per-item = Einmal pro markiertem Element ausführen
user-command-edit-label-context-menus = In Kontextmenüs anzeigen (optional)
user-command-scope-item = Bei einem Element
user-command-scope-background = Bei leerem Bereich
user-command-scope-tree = In der Ordner-Baumansicht
user-command-scope-tab = Bei einer Registerkarte
user-command-edit-browse-title = Ausführbare Datei auswählen
user-command-edit-error-required = Der Anzeigename ist erforderlich
user-command-edit-error-program-or-steps = Geben Sie entweder ein Programm oder Schritte an, nicht beides
user-command-edit-error-steps-with-launch-options = Schritte können nicht mit Argumenten, einem Arbeitsverzeichnis oder der Ausführung pro Element kombiniert werden
user-command-alias-malformed = Verwenden Sie für einen Alias Kleinbuchstaben, Ziffern und Bindestriche (z. B. win-merge)
user-command-alias-builtin = Dieser Alias wird bereits von einem integrierten Befehl verwendet
user-command-alias-duplicate = Dieser Alias wird bereits von einem anderen Benutzerbefehl verwendet
user-command-alias-out-of-band = Zu viele Registrierungen, um diesem einen Alias zu geben
user-command-step-unknown = Der Schritt „{ $name }“ ist kein integrierter Befehl
user-command-step-not-runnable = Der Schritt „{ $name }“ kann nicht über seinen Namen ausgeführt werden
user-command-edit-macro-legend = Verfügbare Makros (Anführungszeichen werden automatisch gesetzt):
user-command-macro-full-path = Vollständiger Pfad des fokussierten Elements
user-command-macro-name = Name des fokussierten Elements
user-command-macro-dir = Aktueller Ordner
user-command-macro-marked = Alle markierten Elemente
user-command-macro-other-pane = Ordner im anderen Bereich
user-command-macro-other-full-path = Element im anderen Bereich (vollständiger Pfad)
user-command-macro-other-name = Name des Elements im anderen Bereich
user-command-macro-other-stem = Name des Elements im anderen Bereich ohne Erweiterung
user-command-macro-other-marked = Alle markierten Elemente im anderen Bereich
user-command-macro-input = Bei der Ausführung eingegebener Text
user-command-macro-app-dir = Ordner von NextFiler
user-command-edit-macro-legend-env = %NAME% — Umgebungsvariable
dialog-settings-category-watch = Aktualisierung
settings-watch-description = Der angezeigte Ordner wird überwacht, sodass Dateien, die von anderen Programmen erstellt, gelöscht oder umbenannt werden, von selbst erscheinen. Leere Felder behalten die Standardwerte. Um die Aktualisierung vorübergehend anzuhalten, verwenden Sie „Automatische Aktualisierung anhalten“ im Menü „Ansicht“ (wird nicht gespeichert).
settings-watch-debounce-label = Änderungen bündeln für (Millisekunden; leer für Standard, { $min }–{ $max })
settings-watch-max-items-label = Automatische Aktualisierung in Ordnern mit mindestens so vielen Elementen beenden (leer oder 0 für keine Begrenzung)
settings-watch-excludes-label = Nicht zu überwachende Ordner (einer pro Zeile; * und ? sind erlaubt; ein Ordner und alles darunter)
settings-watch-close-tab-label = Registerkarte schließen, wenn der angezeigte Ordner nicht mehr existiert (aus: zum nächsten vorhandenen übergeordneten Ordner wechseln)
toast-tab-closed-folder-gone = Registerkarte geschlossen, weil „{ $name }“ nicht mehr existiert
toast-tab-locked = Diese Registerkarte ist gesperrt und kann nicht geschlossen werden.
toast-tab-move-last = Die letzte Registerkarte eines Bereichs kann nicht verschoben werden
dialog-settings-category-navigation = Cursor
settings-navigation-wrap-cursor = Nach oben / unten am Listenende springt zum anderen Ende
settings-navigation-side-arrow-go-up = Nach links im linken Bereich / nach rechts im rechten Bereich wechselt zum übergeordneten Ordner
settings-navigation-root-backspace-drives = Backspace an einem Speicherort ohne übergeordneten Ordner öffnet die Laufwerksliste
settings-navigation-blank-dblclick-go-up = Doppelklick auf leeren Bereich in der Liste wechselt zum übergeordneten Ordner
dialog-settings-category-tab = Registerkarten
settings-tab-new-tab-label = Neue Registerkarten öffnen bei
settings-tab-new-tab-current = Aktueller Ordner
settings-tab-new-tab-home = Start
settings-tab-new-tab-find-existing = Zur vorhandenen Registerkarte wechseln, statt eine doppelte zu öffnen
settings-tab-new-tab-position-label = Neue Registerkarten werden hinzugefügt
settings-tab-new-tab-position-end = Am Ende (Standard)
settings-tab-new-tab-position-adjacent = Neben der aktiven Registerkarte
settings-tab-close-focus-label = Nach dem Schließen zu aktivierende Registerkarte
settings-tab-close-focus-right = Die Registerkarte rechts (Standard)
settings-tab-close-focus-left = Die Registerkarte links
settings-tab-close-focus-first = Die erste Registerkarte
settings-tab-close-focus-last = Die letzte Registerkarte
settings-tab-close-focus-recent = Die zuletzt aktive Registerkarte
settings-tab-remember-drive-dirs = Beim Laufwerkwechsel zum zuletzt auf diesem Laufwerk geöffneten Ordner zurückkehren
dialog-settings-category-startup = Start
settings-startup-label = Beim Start öffnen
settings-startup-restore = Vorherige Sitzung wiederherstellen
settings-startup-folder = Festen Ordner öffnen
settings-startup-home = Start öffnen
settings-startup-browse = Durchsuchen...
settings-startup-register-check = NextFiler starten, wenn ich mich bei Windows anmelde
settings-startup-tray-check = Beim Schließen und Minimieren in den Infobereich der Taskleiste wechseln (zeigt ein Symbol im Infobereich)
settings-startup-hotkey-label = Globale Tastenkombination, um NextFiler in den Vordergrund zu holen
settings-startup-hotkey-note = Kombinieren Sie sie mit Ctrl oder Alt (Shift allein kann nicht registriert werden). Drücken Sie Backspace zum Löschen. Die Modifikatortaste der inkrementellen Suche + Buchstabe (standardmäßig Ctrl+Shift+Buchstabe) ist reserviert.
settings-startup-hotkey-invalid-modifier = Ctrl oder Alt ist erforderlich (Shift allein würde anderen Apps Eingaben wegnehmen). Sie wird nicht registriert.
settings-startup-hotkey-invalid-reserved = Diese Kombination ist reserviert (Modifikatortaste der inkrementellen Suche + Buchstabe, Alt+F4, ...). Sie wird nicht registriert.
settings-startup-hotkey-invalid-key = Diese Taste kann nicht in die Einstellungen geschrieben werden (Ziffernblock, Sonderzeichentasten, ...). Sie wird nicht registriert.
settings-startup-register-failed = Die Registrierung für den Systemstart konnte nicht geändert werden: {$message}
dialog-settings-category-explorer-integration = Explorer-Integration
settings-explorer-integration-description = Fügt dem Menü, das sich beim Rechtsklick auf einen Ordner, ein Laufwerk oder die leere Fläche eines Ordners im Datei-Explorer öffnet, „Mit NextFiler öffnen“ hinzu. Damit wird dieser Ort in einer neuen NextFiler-Registerkarte geöffnet; läuft NextFiler nicht, wird es gestartet. Der Eintrag gilt nur für Ihr Benutzerkonto und benötigt keine Administratorrechte. Unter Windows 11 steht er unter „Weitere Optionen anzeigen“. Wenn Sie die NextFiler-Programmdatei verschieben, drücken Sie hier erneut „OK“, um den neuen Ort zu registrieren.
settings-explorer-integration-enabled = Zum Kontextmenü des Datei-Explorers hinzufügen
settings-explorer-integration-failed = Die Registrierung im Kontextmenü des Datei-Explorers konnte nicht geändert werden: {$message}
shell-context-menu-verb = Mit NextFiler öffnen
dialog-settings-category-file-operations = Dateivorgänge
dialog-settings-category-file-operations-acl = Berechtigungen
dialog-settings-category-file-operations-timestamps = Zeitstempel
dialog-settings-category-file-operations-parallel = Parallele Ausführung
dialog-settings-category-file-operations-verify = Überprüfung
dialog-settings-category-file-operations-attention = Hinweise
dialog-settings-category-file-operations-virtual-trash = Virtueller Papierkorb
settings-file-operations-description = Legen Sie fest, wie beim Kopieren und Verschieben mit der Zugriffssteuerung (NTFS-Berechtigungen) verfahren wird. Beide Standardwerte entsprechen Windows. Eine Änderung schreibt die Berechtigungen der übertragenen Elemente nach Abschluss der Übertragung neu. Dies gilt nur auf lokalen Laufwerken (innerhalb eines Laufwerks oder zwischen zwei Laufwerken) — Cloud- und Netzwerkspeicherorte ignorieren es. Beim Verschieben auf ein anderes Laufwerk werden die Berechtigungen des Zielordners übernommen, sofern Sie nicht die der Quelle beibehalten möchten.
settings-file-operations-copy-acl-label = Berechtigungen bei Kopien und Duplikaten
settings-file-operations-copy-acl-inherit = Vom Zielordner erben (wie in Windows)
settings-file-operations-copy-acl-preserve = Berechtigungen der Quelle beibehalten
settings-file-operations-move-acl-label = Berechtigungen nach dem Verschieben
settings-file-operations-move-acl-keep = Berechtigungen nur auf demselben Laufwerk beibehalten (wie in Windows)
settings-file-operations-move-acl-reinherit = Erneut vom Zielordner erben
settings-file-operations-move-acl-preserve = Berechtigungen der Quelle auch bei anderem Ziellaufwerk beibehalten
settings-file-operations-preserve-dir-timestamps = Änderungsdatum von Ordnern beim Kopieren und Verschieben beibehalten
settings-file-operations-preserve-dir-timestamps-description = Setzt das Änderungsdatum jedes übertragenen Ordners auf das des Quellordners zurück. Wenn deaktiviert, wird es zum Zeitpunkt, zu dem der Inhalt geschrieben wurde. Wenn Sie in einen bereits vorhandenen Ordner zusammenführen, erhält auch dessen eigenes Änderungsdatum das Datum der Quelle. Cloud- und Remote-Speicherorte befolgen dies nur, wo sie das Ändern von Datumsangaben unterstützen.
settings-timestamps-tolerance-label = Toleranz beim Änderungsdatum (Sekunden)
settings-timestamps-tolerance-description = Behandelt zwei Änderungsdaten als gleich, wenn sie sich um höchstens so viele Sekunden unterscheiden. Lassen Sie das Feld leer für 2 Sekunden; geben Sie 0 ein, um exakt zu vergleichen. USB-Sticks (FAT / exFAT) und Archive speichern Datumsangaben in 2-Sekunden-Schritten, und ein Hin- und Rückweg über die Cloud rundet den Sekundenbruchteil ab, sodass identische Dateien ohne diese Einstellung immer wieder als „neuer“ erscheinen. Sie gilt für „Nach Ordnervergleich markieren“, „Ordner synchronisieren“ und die Markierung „neuer“ in der Überschreiben-Abfrage — nicht für die unbeaufsichtigte Regel „Neuere Kopie behalten“.
settings-parallel-check = Vorgänge auf voneinander unabhängigen Laufwerken gleichzeitig ausführen
settings-parallel-description = Wenn aktiviert, werden Kopier-, Verschiebe-, Duplizier-, Komprimier- und Extrahiervorgänge, deren Quelle und Ziel sich auf völlig verschiedenen Laufwerken (oder unterschiedlichen Netzwerkfreigaben oder Cloud-Konten) befinden, gleichzeitig ausgeführt. Vorgänge, die dasselbe Laufwerk betreffen, laufen wie bisher nacheinander. Das kann zwischen SSDs oder über ein Netzwerk schneller sein, auf einer Festplatte aber langsamer, weil der Schreib-/Lesekopf häufiger positioniert werden muss; daher ist es standardmäßig deaktiviert. Der Laufwerkstyp wird nie automatisch erkannt.
settings-verify-check = Kopien nach Abschluss überprüfen (Standard)
settings-verify-move-check = Verschiebungen vor dem Löschen der Quelle überprüfen (Standard)
settings-verify-description = Nach Abschluss eines Kopiervorgangs werden Quelle und Kopie zurückgelesen und mit SHA-256 verglichen. Jedes Element, das nicht übereinstimmt, erscheint in der Liste, die nach Abschluss des Vorgangs angezeigt wird. Sie können dies im Zieldialog für einen einzelnen Kopiervorgang ein- oder ausschalten. Es dauert ungefähr so lange wie das erneute Lesen der Dateien und ist daher standardmäßig deaktiviert. Ob ein Verschiebevorgang überprüft wird, entscheidet die zweite Option: Beim Verschieben über Laufwerke oder Clouds hinweg wird das Element kopiert, verglichen, und die Quelle wird nur bei übereinstimmenden Elementen gelöscht. Ein Verschieben innerhalb desselben Laufwerks schreibt den Inhalt nicht neu und wird daher nicht überprüft.
settings-attention-flash-check = Schaltfläche in der Taskleiste blinken lassen, wenn das Fenster nicht im Vordergrund ist
settings-attention-restore-check = Fenster wiederherstellen, wenn es minimiert ist
settings-attention-description = Lenkt Ihre Aufmerksamkeit auf das Fenster, wenn alle Dateivorgänge abgeschlossen sind oder ein Vorgang auf halbem Weg anhält und auf Ihre Antwort wartet, etwa bei einer Überschreiben-Abfrage oder einem Archivkennwort. Das Blinken endet, sobald Sie das Fenster in den Vordergrund holen. Jedes Fenster wird einzeln beurteilt, und eine integrierte Befehlsfolge benachrichtigt Sie einmal, wenn ihr letzter Schritt abgeschlossen ist. Beide Optionen sind standardmäßig deaktiviert.
settings-virtual-trash-description = Hält Elemente, die Sie an Speicherorten ohne Papierkorb löschen (Netzwerkfreigaben, Wechseldatenträger, SFTP/FTP, WebDAV, S3 usw.), eine Zeit lang beiseite, damit Rückgängig sie zurückholen kann. Eine Änderung gilt für Löschvorgänge ab diesem Zeitpunkt.
settings-virtual-trash-days-label = Aufbewahrungsdauer in Tagen
settings-virtual-trash-days-description = Leer lassen für den Standard von { $default } Tagen. 0 schaltet den Virtuellen Papierkorb aus, sodass das Löschen an einem Speicherort ohne Papierkorb wie bisher endgültig ist. Das Maximum beträgt { $max } Tage. Abgelaufene Elemente werden entfernt, sobald das nächste Mal etwas beiseitegelegt wird.
settings-virtual-trash-max-label = Größenlimit pro Löschvorgang (MB)
settings-virtual-trash-max-description = Leer lassen für den Standard von { $default } MB (1 bis { $max } MB). Ein Löschvorgang, dessen Gesamtgröße dies überschreitet, wird angehalten, ohne etwas zu löschen, und verweist Sie auf Shift+Delete (endgültig löschen).
dialog-settings-category-confirm-automation = Bestätigungen
dialog-settings-category-confirm-before = Vor der Ausführung
dialog-settings-category-unmarked = Ohne Markierung
dialog-settings-category-confirm-unattended = Unbeaufsichtigt
settings-confirm-before-description = Legt fest, bei welchen Vorgängen vor dem Start angehalten und nachgefragt wird.
settings-confirm-before-copy = Vor dem Start eines Kopiervorgangs nachfragen
settings-confirm-before-move = Vor dem Start eines Verschiebevorgangs nachfragen
settings-confirm-before-delete = Vor dem Löschen in den Papierkorb nachfragen
settings-confirm-before-delete-permanent = Vor dem endgültigen Löschen (ohne Papierkorb) nachfragen
settings-confirm-before-ask-destination = Nach dem Ziel zum Kopieren oder Verschieben fragen (gegenüberliegender Bereich vorgegeben)
settings-confirm-before-checks-description = Die beiden Löschoptionen sind standardmäßig aktiviert; wenn Sie eine deaktivieren, wird das Löschen ohne Nachfrage ausgeführt. Kopieren und Verschieben fragen auch bei Drag-and-Drop und beim Einfügen nach, nie jedoch bei der Wiederherstellungsübertragung von Rückgängig. Das Duplizieren mehrerer Elemente fragt nur nach, wenn Kopieren aktiviert ist.
settings-confirm-before-unmarked-label = Wenn eine Vorgangstaste gedrückt wird und nichts markiert ist
settings-confirm-before-unmarked-operate = Auf das Element unter dem Cursor anwenden (Standard)
settings-confirm-before-unmarked-mark = Das Element unter dem Cursor markieren (nicht ausführen)
settings-confirm-before-unmarked-nothing = Nichts tun
settings-confirm-before-unmarked-description = Gilt für Vorgänge, die auf die markierten Elemente wirken: kopieren, verschieben, löschen, komprimieren, extrahieren. Bei „Das Element unter dem Cursor markieren“ markiert der erste Tastendruck das Element, und ein zweiter führt den Vorgang aus. Befehle, die nur das Element unter dem Cursor betrachten, und solche, die auf einen Knoten der Baumansicht wirken, bleiben unverändert.
settings-confirm-automation-description = Legt fest, ob nachgefragt wird, wenn ein Element mit demselben Namen gefunden wird. Standard ist das bisherige Verhalten: Es wird jedes Mal nachgefragt.
settings-confirm-automation-unattended-label = Unbeaufsichtigter Modus (Verhalten bei Elementen mit demselben Namen)
settings-confirm-automation-unattended-off = Nachfragen (Standard)
settings-confirm-automation-unattended-overwrite = Ohne Nachfrage überschreiben
settings-confirm-automation-unattended-skip = Ohne Nachfrage überspringen
settings-confirm-automation-unattended-keep-both = Ohne Nachfrage beide behalten
settings-confirm-automation-unattended-newer = Ohne Nachfrage das neuere behalten
settings-confirm-automation-unattended-description = Alles außer „Nachfragen“ führt Kopier- und Verschiebevorgänge ohne die Überschreiben-Bestätigung direkt mit der gewählten Aktion aus. Ein am Ziel bereits vorhandener Ordner wird zusammengeführt, sodass die Auswahl für jede gleichnamige Datei gilt. Die Wiederherstellungsübertragung von Rückgängig fragt immer nach, unabhängig von dieser Einstellung. Bei „Beide behalten“ legt Windows bei Übertragungen innerhalb dieses PCs den neuen Namen fest, während Cloud- und Remote-Speicherorte das Suffix „~1“ erhalten. Bei „Das neuere behalten“ werden Elemente mit unbekanntem Änderungsdatum übersprungen.
dialog-settings-category-icons = Symbole
settings-icons-description = Legen Sie fest, wie Symbole ermittelt werden. Einfache Symbole stammen allein aus der Dateinamenerweiterung und den Dateiattributen, sodass nichts aus der Datei selbst gelesen wird und Netzwerkpfade Sie nie warten lassen. Dafür werden Überlagerungen wie der Verknüpfungspfeil nicht gezeichnet, und ausführbare Dateien zeigen ein gemeinsames Symbol statt des in ihnen enthaltenen.
settings-icons-mode-label = Symbole ermitteln
settings-icons-mode-normal = Normal (jedes Element lesen)
settings-icons-mode-network-simple = Einfach, nur für Netzwerkpfade
settings-icons-mode-simple = Immer einfach
settings-icons-timeout-label = Wenn eine Abfrage länger dauert, ab dann einfache Symbole für dieses Laufwerk oder diese Freigabe verwenden (Millisekunden; leer oder 0 zum Deaktivieren, { $min }–{ $max })
settings-icons-extensions-label = Erweiterungen, die immer einfache Symbole verwenden (eine pro Zeile; exe oder .exe)
dialog-settings-category-migemo = Inkrementelle Suche
settings-isearch-match-substring = An beliebiger Stelle im Dateinamen übereinstimmen (Teilzeichenfolge)
settings-migemo-description = Ermöglicht es der inkrementellen Suche, japanische Dateinamen zu finden, die in Romaji eingegeben werden (kessan findet 決算資料.xlsx). Es ist kein Wörterbuch enthalten; verweisen Sie auf eine Datei, die Sie separat bezogen haben. Bis dahin berücksichtigt die Suche nur ASCII-Buchstaben.
settings-migemo-enabled = Migemo verwenden
settings-migemo-dict-label = Wörterbuchdatei
settings-migemo-browse = Durchsuchen...
settings-migemo-browse-title = Migemo-Wörterbuchdatei auswählen
settings-migemo-browse-filter-all = Alle Dateien
settings-migemo-status-disabled = Status: Kein Wörterbuch konfiguriert (nur ASCII-Buchstaben werden berücksichtigt)
settings-migemo-status-loading = Status: Wörterbuch wird geladen...
settings-migemo-status-ready = Status: Wörterbuch geladen ({ $count } Lesungen)
settings-migemo-status-failed = Status: Das Wörterbuch konnte nicht geladen werden ({ $reason })
dialog-settings-category-search = Index
settings-search-everything-check = Everything für die Suche in lokalen Ordnern verwenden
settings-search-everything-status-running = Status: Everything { $version } wird ausgeführt
settings-search-everything-status-missing = Status: Everything wird nicht ausgeführt. Suchen durchsuchen die Ordner wie bisher.
settings-search-everything-description = Wenn voidtools Everything ausgeführt wird, werden Suchen unterhalb eines lokalen Ordners aus dessen Index beantwortet, statt den Ordnerbaum zu durchsuchen; das ist auf großen Laufwerken deutlich schneller. Die Ergebnisse sind dieselben; Ordner, die Everything nicht indiziert (Netzlaufwerke, ausgeschlossene Ordner), und Bedingungen, die es nicht ausdrücken kann (content:, empty:folders, Platzhalter mit `;` oder `[`, reguläre Ausdrücke der Form m/…/), werden automatisch wieder durch Durchsuchen der Ordner behandelt.
settings-theme-label = Design
settings-theme-system = System
settings-theme-light = Hell
settings-theme-dark = Dunkel
settings-theme-effects-label = Darstellungseffekte
settings-theme-effects-backdrop = Transluzente Hintergründe verwenden (Mica und Acrylic)
settings-theme-effects-animations = Animationen verwenden
settings-theme-effects-description = Wenn Sie das Kontrollkästchen deaktivieren, werden Hintergründe deckend gezeichnet, und Hover-Übergänge sowie die Registerkartenanimation entfallen. Nutzen Sie dies, wenn Darstellungsfehler auftreten oder bei Verwendung von Remotedesktop. Bei aktivierter Option werden weiterhin Hoher Kontrast und die Windows-Animationseinstellung beachtet.
settings-font-family-label = Schriftart
settings-font-size-label = Schriftgrad
settings-bookmarks-btn-add = Hinzufügen
settings-bookmarks-cascade = Als Kaskadenmenü erweitern
settings-bookmarks-alias = Alias:
settings-bookmarks-alias-title = Alias
settings-bookmarks-alias-invalid = Leerzeichen und \ / : sind nicht zulässig, und ein Alias darf nicht mit $ oder ~ beginnen (bis zu 64 Zeichen). Geben Sie /Name in die Adressleiste ein, um ihn zu öffnen.
settings-bookmarks-alias-duplicate = Ein anderes Lesezeichen verwendet diesen Alias bereits (Groß-/Kleinschreibung wird ignoriert).
settings-bookmark-show-folder-bar = Ordnerleiste anzeigen
dialog-settings-category-mark-presets = Voreinstellungen
settings-mark-presets-name-label = Name
settings-mark-presets-pattern-label = Muster
settings-mark-presets-btn-save = Speichern
settings-mark-presets-hint = Hier registrierte Muster können über „Nach Voreinstellung markieren“ abgerufen werden. Geben Sie einen Namen ein und klicken Sie auf „Speichern“, um eines hinzuzufügen; ein vorhandener Name wird ersetzt. Die Reihenfolge hier entspricht der Reihenfolge im Menü.
settings-mark-presets-syntax = Das Format lautet [Schalter] Muster. -D nur Ordner / -F nur Dateien / -U Markierungen aufheben / -! Markierungen umkehren / -- Ende der Schalter. Schreiben Sie m/…/ für einen regulären Ausdruck (Groß-/Kleinschreibung wird ignoriert; mit (?-i) wird sie berücksichtigt).
dialog-settings-category-saved-filters = Voreinstellungen
settings-saved-filters-name-label = Name
settings-saved-filters-query-label = Bedingung
settings-saved-filters-hint = Hier registrierte Bedingungen können über „Nach Voreinstellung filtern“, „Mit gespeichertem Filter suchen“ und „Gefilterte kopieren/verschieben/löschen“ abgerufen werden. Geben Sie einen Namen ein und klicken Sie auf „Speichern“, um eine hinzuzufügen; ein vorhandener Name wird ersetzt. Die Reihenfolge hier entspricht der Reihenfolge in der Liste.
settings-saved-filters-syntax = Die Bedingung verwendet dieselbe Syntax wie der Schnellfilter bzw. die Suche (z. B. *.jpg size:>=1MB after:2026-01-01). Ob das Format gültig ist, wird bei der Verwendung geprüft.
dialog-settings-category-global-hide = Immer ausgeblendet
settings-global-hide-description = Dateien und Ordner, deren Namen diesen Mustern entsprechen, werden in jedem Ordner aus der Liste und der Baumansicht ausgelassen. Nur vollständige Namensübereinstimmungen zählen (desktop.ini blendet xdesktop.ini.bak nicht aus). Um vorübergehend alles zu sehen, verwenden Sie im Menü „Ansicht“ den Eintrag „Muster für immer ausgeblendete Elemente aussetzen“ (wird nicht gespeichert).
settings-global-hide-patterns-label = Immer auszublendende Namen (einer pro Zeile; * und ? sind zulässig; Groß-/Kleinschreibung wird ignoriert)
dialog-settings-category-settings-transfer = Sicherung
settings-transfer-description = Fasst Ihre Einstellungen (config.toml, Datei-Tags und Registerkartengruppen) in einer einzigen ZIP-Datei zusammen, um sie auf einen anderen Computer mitzunehmen oder später wiederherzustellen. Die Tastenbelegung ist Teil von config.toml. Anmeldeinformationen für Cloud und Verbindungen sind nicht enthalten, da sie nur auf diesem Computer entschlüsselt werden können. Exportiert werden die gespeicherten Einstellungen (klicken Sie zuerst auf „OK“, um in diesem Dialogfeld vorgenommene Änderungen zu speichern).
settings-transfer-export-button = Exportieren...
settings-transfer-import-button = Importieren...
settings-transfer-location-label = Speicherort der Einstellungsdatei
settings-transfer-export-title = Einstellungen exportieren
settings-transfer-import-title = Einstellungen importieren
settings-transfer-filter-archive = Einstellungsarchiv (*.zip)
settings-transfer-export-done = Einstellungen exportiert.
    { $path }
settings-transfer-import-confirm = Ihre aktuellen Einstellungen werden durch den Inhalt des ausgewählten Archivs ersetzt.

    Enthalten: { $files }
    Exportiert: { $exported } (NextFiler { $version })

    Eine Generation des bisherigen Inhalts wird daneben mit der Endung .preimport aufbewahrt. Fortsetzen?
settings-transfer-import-runnable-header = Das Archiv legt außerdem diese Programme und Orte fest. NextFiler führt sie selbstständig aus oder öffnet sie, importieren Sie das Archiv daher nur, wenn Sie seiner Herkunft vertrauen:
settings-transfer-runnable-open-rule = Öffnen mit
settings-transfer-runnable-viewer = Betrachter
settings-transfer-runnable-editor = Texteditor
settings-transfer-runnable-diff = Vergleichstool
settings-transfer-runnable-user-command = Benutzerbefehl
settings-transfer-runnable-migemo-dictionary = Migemo-Wörterbuch (wird beim Start gelesen)
settings-transfer-runnable-network-location = Netzwerkort (wird beim Start geöffnet)
settings-transfer-import-runnable-more = …und { $count } weitere
settings-transfer-import-sign-in-header = Das Archiv ändert außerdem die App, bei der die Cloud-Anmeldung erfolgt. Wenn Sie sich danach anmelden, erhält diese App Zugriff auf Ihren Speicher. Steht unten eine Google-Drive- oder Box-App, wird dieser Dienst direkt nach dem Import abgemeldet; die anderen Dienste wechseln beim nächsten Start und erfordern möglicherweise eine erneute Anmeldung. Importieren Sie das Archiv daher nur, wenn Sie seiner Herkunft vertrauen:
settings-transfer-import-done = Einstellungen importiert. Sie werden sofort wirksam, ohne dass NextFiler neu gestartet werden muss.
settings-transfer-error-title = Einstellungen exportieren / importieren
settings-transfer-error-nothing-to-export = Es wurden keine Einstellungsdateien zum Exportieren gefunden.
settings-transfer-error-destination-is-settings = Das Exportziel ist selbst eine Einstellungsdatei. Wählen Sie einen anderen Namen (ein Export dorthin würde genau die Einstellungen überschreiben, die Sie sichern).
    { $path }
settings-transfer-error-unreadable-content = { $file } im Archiv konnte nicht gelesen werden. Ihre Einstellungen wurden nicht geändert.
settings-transfer-error-not-archive = Die ausgewählte Datei kann nicht als NextFiler-Einstellungsarchiv gelesen werden. Wählen Sie eine mit „Exportieren“ erstellte ZIP-Datei.
settings-transfer-error-unsupported-format = Dieses Archiv wurde mit einer neueren Version von NextFiler exportiert. Aktualisieren Sie NextFiler, um es zu importieren.
settings-transfer-error-backup-failed = Der Import wurde abgebrochen, da die aktuellen Einstellungen nicht gesichert werden konnten. Es wurde nichts geändert.
    { $path }
settings-transfer-error-io = Eine Datei konnte nicht gelesen oder geschrieben werden.
    { $path }
op-goto-title = Zu Speicherort wechseln
shell-network = Netzwerk
shell-recycle-bin = Papierkorb
tree-home = Start
tree-section-pinned = Angeheftet
tree-section-tags = Tags
tree-section-drives = Laufwerke
tree-section-cloud = Cloud-Laufwerke
tree-section-synced = Synchronisierte Ordner
tree-section-wsl = WSL
tree-section-devices = Geräte
tree-sharepoint = SharePoint
tree-onedrive = OneDrive
tree-google-drive = Google Drive
tree-dropbox = Dropbox
tree-box = Box
tree-pcloud = pCloud
tree-onedrive-personal = OneDrive Personal
tree-onedrive-business = OneDrive Business
home-section-recent = Zuletzt verwendete Dateien
home-empty = Hier gibt es nichts anzuzeigen
login-confirm-title = Anmeldung erforderlich
login-confirm-message = Sie sind nicht bei { $service } angemeldet. Möchten Sie sich jetzt anmelden?
sharepoint-site-dialog-title = SharePoint-Website hinzufügen
sharepoint-site-url-label = Website-URL:
sharepoint-site-name-label = Name (optional):
sharepoint-site-dialog-error-empty-url = Geben Sie die URL der SharePoint-Website ein.
menu-cloud-manage = Cloud-Verbindungen verwalten(&C)...
cloud-connections-dialog-title = Verbindungen zu Cloud-Speichern verwalten
cloud-connections-col-service = Dienst
cloud-connections-col-label = Name
cloud-connections-col-path = Pfad / URL
cloud-connections-btn-add = Hinzufügen
cloud-connections-btn-edit = Bearbeiten
cloud-connections-btn-delete = Löschen
cloud-connection-edit-title-add = Verbindung hinzufügen
cloud-connection-edit-title-edit = Verbindung bearbeiten
cloud-connection-edit-label-url = URL:
cloud-connection-edit-label-name = Anzeigename (optional):
cloud-connections-service-sharepoint = SharePoint
cloud-connections-service-onedrive = OneDrive
cloud-connections-service-google-drive = Google Drive
cloud-connections-service-dropbox = Dropbox
cloud-connections-service-box = Box
cloud-connections-service-other = Andere
cloud-connection-edit-error-invalid-url = Die URL wird nicht als Cloud-Speicherort erkannt. Geben Sie eine SharePoint-, OneDrive- oder Dropbox-URL oder einen Pfad der Form gdrive://, box:// oder pcloud:// ein. Ein in NextFiler öffenbarer Ordner kann auch über „Lesezeichen umschalten“ hinzugefügt werden.
cloud-connection-edit-error-empty-url = Geben Sie eine URL ein.
cloud-connection-edit-error-duplicate = Dieser Speicherort ist bereits ein Lesezeichen.
menu-connection-manage = Verbindungen verwalten(&N)...
connections-dialog-title = Verbindungen verwalten
connections-col-protocol = Protokoll
connections-col-endpoint = Endpunkt
connections-col-status = Status
connections-status-connected = Verbunden
connections-status-disconnected = Nicht verbunden
connections-btn-new = Neu
connections-btn-edit = Bearbeiten
connections-btn-disconnect = Trennen
connections-btn-forget = Löschen
connections-new-sftp = SFTP...
connections-new-ftp = FTP / FTPS...
connections-new-webdav = WebDAV...
connections-new-s3 = S3 / S3-kompatibel...
connections-new-seafile = Seafile...
connections-new-mega = MEGA...
connections-forget-confirm-title = Gespeicherte Verbindung löschen
connections-forget-confirm-message = „{$endpoint}“ wird gelöscht. Die Verbindungseinstellungen, die gespeicherten Anmeldeinformationen und der Eintrag zum vertrauenswürdigen Hostschlüssel / Serverzertifikat werden vollständig entfernt. Dies kann nicht rückgängig gemacht werden. Möchten Sie fortfahren?
connections-error-forget-failed = Die gespeicherte Verbindung konnte nicht gelöscht werden: {$message}
progress-operation-sync-scan = Nach Unterschieden wird gesucht...
progress-operation-sync-apply = Ordner werden synchronisiert...
sync-scan-progress = { $count ->
    [one] { $count } Unterschied gefunden...
   *[other] { $count } Unterschiede gefunden...
}
toast-sync-needs-dual = Die Ordnersynchronisierung erfordert die Zweibereichsansicht
toast-sync-synthetic-view = Es können nur echte Ordner synchronisiert werden
toast-sync-shell-location = Shell-Speicherorte können nicht synchronisiert werden
toast-sync-target-not-writable = Die Synchronisierung ist nicht möglich, da das Ziel nicht beschreibbar ist
toast-sync-no-differences = Keine Unterschiede gefunden
toast-sync-overlapping = Quelle und Ziel sind derselbe Ordner, oder einer liegt im anderen
sync-preview-title = Ordner synchronisieren
sync-preview-paths = {$source}  →  {$target}
sync-preview-mode = Modus:
sync-preview-mode-update = Aktualisieren (nur neue und fehlende)
sync-preview-mode-mirror = Spiegeln (rechts an links angleichen)
sync-preview-col-action = Aktion
sync-preview-col-path = Pfad
sync-preview-col-size = Größe
sync-preview-col-reason = Grund
sync-preview-op-copy = → Kopieren
sync-preview-op-overwrite = → Überschreiben
sync-preview-op-copy-back = ← Kopieren
sync-preview-op-overwrite-back = ← Überschreiben
sync-preview-op-delete = Löschen
sync-preview-op-none = (nichts)
sync-preview-op-keep-untrashable = Behalten (kein Papierkorb)
sync-preview-manual-mark = {" "}*
sync-preview-reason-source-only = Nur links
sync-preview-reason-target-only = Nur rechts
sync-preview-reason-content = Inhalt unterschiedlich
sync-preview-reason-size = Größe unterschiedlich
sync-preview-reason-source-newer = Links ist neuer
sync-preview-reason-target-newer = Rechts ist neuer
sync-preview-reason-same = Gleich
sync-preview-options = Vergleichen:
sync-preview-opt-ignore-date = Datumsangaben ignorieren(&I)
sync-preview-opt-content = Inhalt vergleichen (erneutes Durchsuchen)(&c)
sync-preview-row-forward = → Nach rechts(&T)
sync-preview-row-reverse = ← Nach links(&l)
sync-preview-row-skip = Ausschließen(&x)
sync-preview-row-default = Standard(&D)
sync-preview-folder = Ordner
sync-preview-summary = {$copies} zu kopieren / {$deletes} zu löschen
sync-preview-summary-back = {" "}/ {$count} von rechts nach links
sync-preview-skipped-links = { $count ->
    [one] {" "}({ $count } Link übersprungen)
   *[other] {" "}({ $count } Links übersprungen)
}
sync-preview-unreadable = { $count ->
    [one] {" "}/ { $count } Ordner konnte nicht gelesen werden und wurde nicht durchsucht
   *[other] {" "}/ { $count } Ordner konnten nicht gelesen werden und wurden nicht durchsucht
}
sync-preview-unreadable-files = { $count ->
    [one] {" "}/ { $count } Datei konnte nicht gelesen werden; Inhalt nicht verglichen
   *[other] {" "}/ { $count } Dateien konnten nicht gelesen werden; Inhalt nicht verglichen
}
sync-preview-untrashable = { $count ->
    [one] {" "}/ { $count } Element behalten: kann nicht in den Papierkorb
   *[other] {" "}/ { $count } Elemente behalten: können nicht in den Papierkorb
}
sync-preview-overwrite-no-copy = { $count ->
    [one] {" "}/ { $count } Datei ohne Kopie überschrieben: Virtueller Papierkorb ist aus
   *[other] {" "}/ { $count } Dateien ohne Kopie überschrieben: Virtueller Papierkorb ist aus
}
sync-preview-execute = Ausführen(&R)
toast-folder-size-no-target = Keine Elemente zum Messen ausgewählt
toast-file-type-summary-none = Es gibt nichts zusammenzufassen
toast-export-list-none = Es gibt nichts zu exportieren
toast-export-list-done = { $count ->
    [one] { $count } Element nach { $file } exportiert
   *[other] { $count } Elemente nach { $file } exportiert
}
toast-export-list-partial = { $count ->
    [one] { $count } Element nach { $file } exportiert (nicht lesbare Ordner: { $unreadable }; deren Inhalt ist nicht enthalten)
   *[other] { $count } Elemente nach { $file } exportiert (nicht lesbare Ordner: { $unreadable }; deren Inhalt ist nicht enthalten)
}
progress-operation-hash-files = Dateien werden überprüft...
progress-operation-fetch-for-diff = Dateien für das Vergleichstool werden abgerufen...
progress-operation-fetch-for-edit = Eine Datei zum Bearbeiten wird abgerufen...
progress-operation-fetch-for-open = Die zu öffnende Datei wird abgerufen...
progress-operation-write-back = Die bearbeitete Datei wird hochgeladen...
toast-file-verify-no-files = Keine Dateien zum Überprüfen ausgewählt (Ordner werden nicht unterstützt)
file-verify-title = Dateien überprüfen
op-create-checksum-title = Prüfsummendatei erstellen
op-verify-checksum-title = Mit Prüfsummendatei überprüfen
op-analyze-text-title = Textcodierung erkennen
op-convert-text-title = Textcodierung konvertieren
op-rotate-images-title = Bilder drehen
file-verify-col-file = Datei
file-verify-col-item = Element
file-verify-col-value = Wert
file-verify-no-algorithm = {"—"}
file-verify-error = Berechnung nicht möglich: {$message}
file-verify-summary = { $files ->
    [one] Hashwerte für { $files } Datei berechnet
   *[other] Hashwerte für { $files } Dateien berechnet
}
file-verify-summary-failed = { $count ->
    [one] {" "}/ {$count} konnte nicht gelesen werden
   *[other] {" "}/ {$count} konnten nicht gelesen werden
}
file-verify-summary-signature-trusted = { $count ->
    [one] {" "}/ { $count } Signatur gültig
   *[other] {" "}/ { $count } Signaturen gültig
}
file-verify-summary-signature-problem = { $count ->
    [one] {" "}/ { $count } Signatur muss geprüft werden
   *[other] {" "}/ { $count } Signaturen müssen geprüft werden
}
file-verify-summary-signature-unsigned = {" "}/ {$count} nicht signiert
file-verify-summary-signature-skipped = {" "}/ Signaturen werden nur für lokale Dateien überprüft
file-verify-item-signature = Digitale Signatur
file-verify-item-signature-kind = Signaturtyp
file-verify-item-signer = Signiert von
file-verify-item-issuer = Ausgestellt von
file-verify-item-timestamp = Zeitstempel
file-verify-signature-trusted = ✓ Gültig
file-verify-signature-none = Nicht signiert
file-verify-signature-not-applicable = Dieses Format kann keine Signatur enthalten
file-verify-signature-malformed = ✗ Die Signatur kann nicht gelesen werden
file-verify-signature-bad-digest = ✗ Die Datei wurde nach dem Signieren geändert
file-verify-signature-untrusted-root = ✗ Dem Stammzertifikat wird nicht vertraut
file-verify-signature-distrusted = ✗ Ausdrücklich als nicht vertrauenswürdig festgelegt
file-verify-signature-expired = ✗ Das Zertifikat ist abgelaufen
file-verify-signature-revoked = ✗ Das Zertifikat wurde widerrufen
file-verify-signature-revocation-unknown = ✗ Es konnte nicht festgestellt werden, ob das Zertifikat widerrufen wurde
file-verify-signature-not-trusted = ✗ Nicht vertrauenswürdig
file-verify-signature-unknown = ✗ Überprüfung nicht möglich ({$code})
file-verify-signature-error = Überprüfung nicht möglich: {$message}
file-verify-signature-catalog = Katalogsignatur (nicht in der Datei selbst eingebettet)
file-verify-changed-during-check = Die Datei hat sich während der Überprüfung geändert, daher ist das Ergebnis nicht aussagekräftig
file-verify-identity-unknown = Es konnte nicht bestätigt werden, dass die Datei während der Überprüfung unverändert blieb
file-verify-expected-label = Erwarteter Wert:
file-verify-verdict-match = ✓ Entspricht dem {$algorithm} von {$name}
file-verify-verdict-match-multiple = { $count ->
    [one] ✓ Entspricht dem { $algorithm } von { $count } ausgewählten Datei
   *[other] ✓ Entspricht dem { $algorithm } von { $count } ausgewählten Dateien
}
file-verify-verdict-mismatch = ✗ Entspricht dem {$algorithm} keiner ausgewählten Datei
file-verify-verdict-mismatch-partial = ✗ Entspricht dem {$algorithm} keiner Datei, die überprüft werden konnte ({$count} nicht überprüft)
file-verify-verdict-unverifiable = Es konnte keine Datei überprüft werden ({$count} nicht überprüft)
file-verify-verdict-unrecognized = Kein erkennbarer Hashwert (MD5 hat 32, SHA-1 hat 40, SHA-256 hat 64 Hexadezimalziffern)
file-verify-copy = Kopieren(&C)
file-verify-copy-all = Alle kopieren(&A)
progress-operation-create-checksum = Prüfsummendatei wird erstellt...
progress-operation-verify-checksum = Überprüfung mit Prüfsummendatei...
progress-operation-analyze-text = Textcodierung wird erkannt...
progress-operation-convert-text = Textcodierung wird konvertiert...
progress-operation-rotate-images = Bilder werden gedreht...
checksum-create-title = Prüfsummendatei erstellen
checksum-create-targets = { $count ->
    [one] { $count } Datei
   *[other] { $count } Dateien
}
checksum-create-format-label = Format:
checksum-create-mode-label = Ausgabe:
checksum-create-mode-combined = Eine Datei für alle(&O)
checksum-create-mode-per-file = Eine Datei pro Datei(&E)
checksum-create-name-label = Dateiname(&N):
toast-checksum-no-files = Keine Dateien ausgewählt (Ordner sind nicht enthalten)
toast-checksum-create-unsupported = In diesem Ordner können keine Prüfsummen erstellt werden
toast-checksum-create-link = Links können nicht einbezogen werden: {$name}
toast-checksum-verify-unsupported = An diesem Speicherort ist keine Überprüfung mit einer Prüfsummendatei möglich
toast-checksum-created = { $count ->
    [one] { $count } Prüfsummendatei erstellt
   *[other] { $count } Prüfsummendateien erstellt
}
toast-checksum-sfv-unrepresentable = SFV kann keine Namen speichern, die mit „;“ beginnen
toast-checksum-sfv-backslash-newline = SFV kann keine Namen speichern, die „\“ oder Zeilenumbrüche enthalten
toast-checksum-sfv-trailing-space = SFV kann keine Namen speichern, die mit einem Leerzeichen enden
toast-checksum-slash = Prüfsummendateien können keine Namen speichern, die „/“ enthalten
toast-checksum-per-file-unplaceable = Für Dateien, deren Namen „:“ oder „\“ enthalten, kann nicht je eine Prüfsummendatei erstellt werden
toast-checksum-combined-name-invalid = Dieser Ausgabename kann nicht verwendet werden (z. B. „/“, „\“ oder „:“)
checksum-verify-title = Mit Prüfsummendatei überprüfen
checksum-verify-col-status = Ergebnis
checksum-verify-col-source = Prüfsummendatei
checksum-verify-col-file = Datei
checksum-verify-col-algorithm = Algorithmus
checksum-verify-status-match = ✓ OK
checksum-verify-status-mismatch = ✗ Abweichung
checksum-verify-status-missing = Fehlt
checksum-verify-status-unreadable = Nicht lesbar: {$message}
checksum-verify-status-unreadable-plain = Nicht lesbar
checksum-verify-status-unresolvable = Speicherort kann nicht aufgelöst werden
checksum-verify-status-ambiguous = Mehrere Elemente haben diesen Namen
checksum-verify-source-read-failed = Die Prüfsummendatei kann nicht gelesen werden: {$message}
checksum-verify-source-too-large = Zu groß für eine Prüfsummendatei
checksum-verify-source-no-entries = Keine lesbaren Zeilen (SHA-256 / SHA-1 / MD5 / SFV werden unterstützt)
checksum-verify-summary = OK {$matched}, Abweichung {$mismatch}, fehlend {$missing}, nicht lesbar {$unreadable}
checksum-verify-summary-unresolvable = {", "}nicht aufgelöst {$count}
checksum-verify-summary-unreadable-lines = {" / "}nicht lesbare Zeilen {$count}
checksum-verify-copy = Ergebnisse kopieren(&C)
text-convert-title = Textcodierung / Zeilenenden konvertieren
text-convert-col-name = Datei
text-convert-col-encoding = Codierung
text-convert-col-eol = Zeilenenden
text-convert-col-sample = Anfang
text-convert-col-status = Status
text-convert-source-label = Quelle für ausgewählte Zeilen(&S):
text-convert-source-detected = Wie erkannt
text-convert-target-label = Konvertieren in(&T):
text-convert-eol-label = Zeilenenden(&L):
text-convert-eol-keep = Unverändert lassen
text-convert-eol-none = Keine
text-convert-eol-mixed = Gemischt
text-convert-keep-backup = Originaldatei als .bak behalten(&B)
text-convert-status-convert = Konvertieren
text-convert-status-unchanged = Unverändert
text-convert-status-binary = Übersprungen (binär)
text-convert-status-undetectable = Übersprungen (nicht erkennbar)
text-convert-status-too-large = Übersprungen (zu groß)
text-convert-status-unreadable = Übersprungen (nicht lesbar: {$reason})
text-convert-summary = Konvertieren {$convert} - Unverändert {$unchanged} - Übersprungen {$excluded}
toast-text-convert-unsupported = In diesem Ordner ist keine Konvertierung möglich
toast-text-convert-no-files = Keine Dateien zu konvertieren
toast-text-converted = { $count ->
    [one] { $count } Datei konvertiert
   *[other] { $count } Dateien konvertiert
}
toast-image-rotate-no-images = Keine drehbaren Bilder (JPEG, PNG, BMP) ausgewählt
toast-image-rotate-unsupported = Bilder können nur in lokalen Ordnern gedreht werden
toast-image-rotate-link = Links können nicht gedreht werden: {$name}
toast-image-rotated = { $count ->
    [one] { $count } Bild gedreht
   *[other] { $count } Bilder gedreht
}
toast-image-rotated-reencoded = { $count ->
    [one] { $count } Bild neu codiert und gedreht
   *[other] { $count } Bilder neu codiert und gedreht
}
toast-image-rotate-skipped-format = { $count ->
    [one] { $count } Datei übersprungen: nicht unterstütztes Format
   *[other] { $count } Dateien übersprungen: nicht unterstütztes Format
}
confirm-image-reencode-title = Bilder drehen
confirm-image-reencode-message = { $count ->
    [one] { $count } JPEG-Bild kann aufgrund seiner Abmessungen nicht verlustfrei gedreht werden.{"\u000A"}Neu codieren und drehen? Die Qualität sinkt geringfügig, und dies kann nicht rückgängig gemacht werden.
   *[other] { $count } JPEG-Bilder können aufgrund ihrer Abmessungen nicht verlustfrei gedreht werden.{"\u000A"}Neu codieren und drehen? Die Qualität sinkt geringfügig, und dies kann nicht rückgängig gemacht werden.
}
toast-text-convert-nothing = Keine Dateien müssen konvertiert werden
toast-text-convert-backup-kept = Schreiben fehlgeschlagen; beibehalten: {$name}{ $others ->
    [0] {""}
   *[other] { " " }und {$others} weitere
}
similar-sort-title = In ähnlich benannte Ordner einsortieren
similar-sort-target-label = Kandidaten:
similar-sort-target-current = Unterordner dieses Ordners ({$count}): {$place}
similar-sort-target-opposite = Unterordner im anderen Bereich ({$count}): {$place}
similar-sort-op-label = Vorgang:
similar-sort-op-move = Verschieben
similar-sort-op-copy = Kopieren
similar-sort-col-name = Name
similar-sort-col-dest = Ziel
similar-sort-col-score = Treffer
similar-sort-no-candidate = (kein Treffer)
similar-sort-summary = { $count ->
    [one] { $count } Element in { $folders } Ordner einsortieren ({$none} ohne Treffer)
   *[other] { $count } Elemente in { $folders } Ordner einsortieren ({$none} ohne Treffer)
}
similar-sort-run = Ausführen
toast-similar-sort-tree = Wählen Sie zuerst Elemente in der Dateiliste aus
toast-similar-sort-unsupported = An diesem Ort kann nicht einsortiert werden
toast-similar-sort-no-folders = Es gibt keine Ordner zum Einsortieren
toast-similar-sort-no-candidates = Keine ähnlich benannten Ordner gefunden
progress-operation-find-duplicates = Doppelte Dateien werden gesucht...
duplicate-scan-progress = { $count ->
    [one] { $count } Datei untersucht...
   *[other] { $count } Dateien untersucht...
}
toast-duplicates-none = Keine doppelten Dateien gefunden
toast-transfer-nothing-matched = Keine Dateien entsprachen der Bedingung
toast-filtered-delete-none = Keine Dateien entsprachen dem gespeicherten Filter{ $skipped ->
    [0] {""}
    [one] { " " }({ $skipped } nicht lesbarer Ordner oder Link wurde nicht geprüft)
   *[other] { " " }({ $skipped } nicht lesbare Ordner oder Links wurden nicht geprüft)
}
duplicate-title = Doppelte Dateien
duplicate-root = Durchsucht: {$path}
duplicate-root-reference = { $count ->
    [one] Kopien von { $count } Referenzdatei gesucht in: {$path}
   *[other] Kopien von { $count } Referenzdateien gesucht in: {$path}
}
duplicate-reference-marker = (Referenz){" "}
duplicate-col-group = Gruppe
duplicate-col-name = Name
duplicate-col-location = Speicherort
duplicate-col-size = Größe
duplicate-summary = Gruppen: {$groups} / { $files ->
    [one] { $files } doppelte Datei
   *[other] { $files } doppelte Dateien
} (wenn pro Gruppe eine Datei behalten wird, werden {$size} frei)
duplicate-summary-reference = Gruppen: {$groups} / { $files ->
    [one] { $files } übereinstimmende Datei
   *[other] { $files } übereinstimmende Dateien
} (wenn die Kopien gelöscht und die Referenzdateien behalten werden, werden {$size} frei)
duplicate-summary-unreadable-files = { $count ->
    [one] {" "}/ { $count } Datei konnte nicht gelesen werden
   *[other] {" "}/ { $count } Dateien konnten nicht gelesen werden
}
duplicate-summary-unreadable-dirs = { $count ->
    [one] {" "}/ { $count } Ordner konnte nicht gelesen werden und wurde nicht durchsucht
   *[other] {" "}/ { $count } Ordner konnten nicht gelesen werden und wurden nicht durchsucht
}
duplicate-summary-skipped-links = { $count ->
    [one] {" "}({$count} Link ausgeschlossen)
   *[other] {" "}({$count} Links ausgeschlossen)
}
duplicate-selection-none = Wählen Sie die zu löschenden Dateien aus
duplicate-selection = {$count} ausgewählt ({$size})
duplicate-select-extras = Alle außer der ersten Datei jeder Gruppe auswählen(&F)
duplicate-select-non-reference = Alle außer Referenzdateien auswählen(&R)
duplicate-clear-selection = Auswahl aufheben(&n)
duplicate-delete = Löschen(&D)
duplicate-options-title = Doppelte Dateien suchen
duplicate-options-roots = Suchen in: {$places}
duplicate-options-reference = Referenz: {$names} ({$count})
duplicate-options-search-in = Suchen in: {$path}
duplicate-options-mode-all = Alle Duplikate suchen(&a)
duplicate-options-mode-reference = Kopien der ausgewählten Dateien suchen(&s)
duplicate-options-filter-label = Filter(&F):
duplicate-options-filter-hint = z. B. *.jpg;*.png size:>1MB after:2024-01-01 - leer lassen, um alle Dateien einzuschließen
duplicate-options-error-dropped-tokens = Diese Bedingungen können nicht verwendet werden, um die Suche nach Duplikaten einzugrenzen: {$tokens}. (Bedingungen, die Dateiinhalte lesen oder Unterordner durchlaufen müssen, Bedingungen mit Bezug auf Tags und Bedingungen, die den Suchbereich festlegen (in: / exclude:), sind nicht verfügbar.)
duplicate-options-error-unreadable-tokens = Eine Bedingung hat einen Wert, der nicht gelesen werden kann: {$tokens}. Korrigieren Sie ihn, um die Suche nach Duplikaten einzugrenzen (z. B. size:<10MB / after:2026-01-01 / type:image)
toast-update-available = Update verfügbar: {$version} (zum Öffnen klicken)
toast-config-load-failed = Konfiguration nicht lesbar; Standardwerte werden verwendet (zum Öffnen klicken)
jump-list-pinned = Angeheftet
jump-list-recent = Zuletzt verwendet
tray-menu-open = Öffnen
tray-menu-new-window = Neues Fenster
tray-menu-exit = Beenden
toast-hotkey-register-failed = Tastenkombination {$chord} kann nicht registriert werden (wird von einer anderen App verwendet)
toast-hotkey-invalid = Die Tastenkombination „{$value}“ in den Einstellungen kann nicht verwendet werden
toast-tray-icon-failed = Das Symbol im Infobereich konnte nicht angezeigt werden (Minimieren in den Infobereich bleibt aus)
acc-name-file-list = Dateiliste
acc-name-folder-tree = Ordnerbaum
acc-name-command-bar = Befehlsleiste
acc-name-drive-bar = Laufwerke
acc-name-folder-bar = Lesezeichen
acc-name-tab-bar = Registerkarten
acc-name-tab-scroll-left = Registerkarten nach links scrollen
acc-name-tab-scroll-right = Registerkarten nach rechts scrollen
acc-name-info-tag-add = Tag hinzufügen
acc-name-info-tag-remove = Tag {$name} entfernen
acc-name-breadcrumb = Pfad
acc-name-address-bar = Adresse
acc-name-preview-pane = Vorschau
acc-name-info-pane = Detailbereich
acc-name-column-header = Spaltenüberschriften
acc-name-menu = Menü
acc-action-open = Öffnen
acc-action-press = Drücken
acc-action-switch = Wechseln
acc-action-navigate = Wechseln zu
acc-action-expand = Erweitern
acc-action-collapse = Reduzieren
acc-name-breadcrumb-chevron = Unterordner von {$name}
acc-detail-separator = {","}{" "}
s3-connect-dialog-title = Mit S3-Speicher verbinden
s3-connect-dialog-endpoint = Endpunkt:
s3-connect-dialog-port = Port:
s3-connect-dialog-region = Region:
s3-connect-dialog-path = Bucket / Pfad:
s3-connect-dialog-access-key = Zugriffsschlüssel-ID:
s3-connect-dialog-secret-key = Geheimer Zugriffsschlüssel:
s3-connect-dialog-use-tls = HTTPS verwenden (empfohlen)
s3-connect-dialog-plain-warning = ⚠ Einfaches HTTP ist nicht verschlüsselt
s3-connect-dialog-save-credentials = Anmeldeinformationen speichern
s3-connect-dialog-connect = Verbinden
s3-connect-dialog-error-empty-endpoint = Bitte geben Sie einen Endpunkt ein (zum Beispiel s3.ap-northeast-1.amazonaws.com)
s3-connect-dialog-error-invalid-port = Bitte geben Sie eine gültige Portnummer ein (1-65535)
s3-connect-dialog-error-empty-access-key = Bitte geben Sie eine Zugriffsschlüssel-ID ein
s3-connect-dialog-error-empty-secret-key = Bitte geben Sie einen geheimen Zugriffsschlüssel ein
menu-s3-connect = Mit S3-Speicher verbinden(&3)...
s3-connect-error-title = S3-Verbindungsfehler
s3-connect-error-failed = Verbindung fehlgeschlagen: { $message }
seafile-connect-dialog-title = Mit Seafile verbinden
seafile-connect-dialog-server = Server:
seafile-connect-dialog-port = Port:
seafile-connect-dialog-username = Benutzername (E-Mail):
seafile-connect-dialog-password = Kennwort:
seafile-connect-dialog-otp = 2FA-Code (optional):
seafile-connect-dialog-use-tls = HTTPS verwenden (empfohlen)
seafile-connect-dialog-plain-warning = ⚠ Einfaches HTTP ist nicht verschlüsselt
seafile-connect-dialog-save-credentials = Anmeldeinformationen speichern
seafile-connect-dialog-connect = Verbinden
seafile-connect-dialog-error-empty-server = Bitte geben Sie einen Server ein (zum Beispiel seafile.example.com)
seafile-connect-dialog-error-invalid-port = Bitte geben Sie eine gültige Portnummer ein (1-65535)
seafile-connect-dialog-error-empty-username = Bitte geben Sie einen Benutzernamen (E-Mail-Adresse) ein
seafile-connect-dialog-error-empty-password = Bitte geben Sie ein Kennwort ein
menu-seafile-connect = Mit Seafile verbinden(&E)...
seafile-connect-error-title = Seafile-Verbindungsfehler
seafile-connect-error-failed = Verbindung fehlgeschlagen: { $message }
seafile-connect-error-otp-required = Dieses Konto verwendet die Zwei-Faktor-Authentifizierung. Geben Sie den 2FA-Code ein und verbinden Sie erneut.
mega-connect-dialog-title = Mit MEGA verbinden
mega-connect-dialog-email = E-Mail:
mega-connect-dialog-password = Kennwort:
mega-connect-dialog-otp = 2FA-Code (optional):
mega-connect-dialog-save-credentials = Angemeldet bleiben (Sitzung speichern)
mega-connect-dialog-connect = Verbinden
mega-connect-dialog-error-empty-email = Bitte geben Sie die E-Mail-Adresse Ihres MEGA-Kontos ein
mega-connect-dialog-error-empty-password = Bitte geben Sie ein Kennwort ein
menu-mega-connect = Mit MEGA verbinden(&K)...
mega-connect-error-title = MEGA-Verbindungsfehler
mega-connect-error-failed = Verbindung fehlgeschlagen: { $message }
mega-connect-error-otp-required = Dieses Konto verwendet die Zwei-Faktor-Authentifizierung. Geben Sie den 2FA-Code ein und verbinden Sie erneut.
mega-connect-error-rejected = Die E-Mail-Adresse, das Kennwort oder der Zwei-Faktor-Code ist falsch.
seafile-error-encrypted-library = Die verschlüsselte Bibliothek „{ $name }“ kann nicht geöffnet werden (Entsperren wird nicht unterstützt)
transfer-report-title-copy = Nicht kopierte Elemente
transfer-report-title-copy-verify = Elemente mit Kopier- oder Überprüfungsproblemen
transfer-report-title-move-verify = Elemente mit Verschiebe- oder Überprüfungsproblemen
transfer-report-title-move = Nicht verschobene Elemente
transfer-report-col-name = Name
transfer-report-col-location = Speicherort
transfer-report-col-reason = Grund
transfer-report-reason-skipped = Übersprungen
transfer-report-reason-failed = Fehlgeschlagen
transfer-report-reason-unknown = Unbekannt
transfer-report-reason-not-attempted = Nicht versucht
transfer-report-reason-verify-mismatch = Abweichung bei der Überprüfung
transfer-report-reason-verify-unreadable = Überprüfung nicht möglich
transfer-report-reason-not-verified = Nicht überprüft (serverseitige Kopie)
transfer-report-reason-verify-mismatch-move = Abweichung bei der Überprüfung (Quelle beibehalten)
transfer-report-reason-verify-unreadable-move = Überprüfung nicht möglich (Quelle beibehalten)
transfer-report-reason-not-verified-move = Nicht überprüft (Quelle beibehalten)
transfer-report-summary = { $count ->
    [one] { $count } Element wurde nicht übertragen. Aktivieren Sie die Elemente, die Sie wiederholen möchten.
   *[other] { $count } Elemente wurden nicht übertragen. Aktivieren Sie die Elemente, die Sie wiederholen möchten.
}
transfer-report-summary-verify = { $count ->
    [one] Bei { $count } Element sind Probleme aufgetreten. Aktivieren Sie die Elemente, die Sie wiederholen möchten.
   *[other] Bei { $count } Elementen sind Probleme aufgetreten. Aktivieren Sie die Elemente, die Sie wiederholen möchten.
}
transfer-report-summary-verify-move = { $count ->
    [one] Bei { $count } Element sind Probleme aufgetreten. Die Quelle wurde beibehalten (ein Problem bei einer Datei in einem Ordner führt dazu, dass der gesamte Ordner beibehalten wird). Aktivieren Sie die Elemente, die Sie wiederholen möchten.
   *[other] Bei { $count } Elementen sind Probleme aufgetreten. Die Quellen wurden beibehalten (ein Problem bei einer Datei in einem Ordner führt dazu, dass der gesamte Ordner beibehalten wird). Aktivieren Sie die Elemente, die Sie wiederholen möchten.
}
transfer-report-retry = Erneut versuchen(&R)
transfer-report-detail-not-queued = Die Übertragung konnte nicht gestartet werden
transfer-report-detail-same-name = Ein anderes Element dieser Übertragung hat denselben Namen
transfer-report-detail-other-kind = Am Ziel befindet sich ein Element der anderen Art (Datei oder Ordner) mit diesem Namen
transfer-report-detail-too-large = Die Datei ist für das Dateisystem des Ziels zu groß
transfer-report-detail-in-use = {$reason} (geöffnet in: {$apps})
op-export-list-title = Dateiliste exportieren
progress-operation-export-list = Dateiliste exportieren
op-copy-dir-tree-title = Ordnerstruktur kopieren
progress-operation-copy-dir-tree = Ordnerstruktur kopieren
export-list-progress-collecting = Wird gesammelt... ({$count})
export-list-col-name = Name
export-list-col-path = Pfad
export-list-col-extension = Erweiterung
export-list-col-size = Größe
export-list-col-modified = Geändert
export-list-col-created = Erstellt
export-list-col-attributes = Attribute
export-list-title = Dateiliste exportieren
export-list-target-checked = { $count ->
    [one] Ziel: { $count } markiertes Element
   *[other] Ziel: { $count } markierte Elemente
}
export-list-target-all = { $count ->
    [one] Ziel: { $count } Element in der Liste
   *[other] Ziel: { $count } Elemente in der Liste
}
export-list-format-label = Format:
export-list-bom = UTF-8-BOM hinzufügen (zum Öffnen in Excel)
export-list-columns-label = Spalten:
export-list-recursive = Inhalt von Unterordnern einbeziehen
export-list-recursive-unavailable = In einige Elemente dieser Liste kann nicht gewechselt werden
export-list-recursive-search = Suchergebnisse können keine Inhalte von Unterordnern enthalten (die Treffer würden doppelt vorkommen)
export-list-save-title = Dateiliste speichern unter
export-list-filter-csv = CSV-Dateien
export-list-filter-tsv = TSV-Dateien
file-type-summary-title = Dateityp-Übersicht
file-type-summary-col-kind = Typ
file-type-summary-col-group = Gruppe
file-type-summary-col-count = Anzahl
file-type-summary-col-size = Größe
file-type-summary-col-share = Anteil
file-type-summary-kind-folder = Ordner
file-type-summary-kind-no-extension = Keine Erweiterung
file-type-summary-selection-only = Nur ausgewählte Elemente(&S)
file-type-summary-total = Elemente: { $count } / insgesamt { $size }
file-type-summary-total-with-folders = Elemente: { $count } / insgesamt { $size } ({ $folders } Ordner ohne Inhalt gezählt)
file-type-group-executable = Ausführbare Datei
file-type-group-image = Bild
file-type-group-audio = Audio
file-type-group-video = Video
file-type-group-document = Dokument
file-type-group-archive = Archiv
file-type-group-folder = Ordner
notification-history-title = Benachrichtigungsverlauf
notification-history-col-time = Zeit
notification-history-col-kind = Art
notification-history-col-message = Meldung
notification-history-summary = { $count ->
    [one] { $count } Benachrichtigung wird angezeigt.
   *[other] Die { $count } neuesten Benachrichtigungen werden angezeigt, die neueste zuerst.
}
notification-history-empty = Es wurden noch keine Benachrichtigungen angezeigt.
operation-log-title = Vorgangsprotokoll
operation-log-search-label = Suchen(&S):
operation-log-col-time = Zeit
operation-log-col-operation = Vorgang
operation-log-col-origin = Herkunft
operation-log-col-outcome = Ergebnis
operation-log-col-target = Ziel
operation-log-origin-forward = Normal
operation-log-origin-undo = Rückgängig
operation-log-origin-redo = Wiederholen
operation-log-target-many = { $first } und { $count } weitere
operation-log-detail-destination = Zielordner: { $path }
operation-log-detail-items = Elemente ({ $count }):
operation-log-detail-truncated = { $count ->
    [one] { $count } weiteres Element wurde nicht aufgezeichnet (von einem Vorgang werden nur die ersten { $limit } Elemente gespeichert).
   *[other] { $count } weitere Elemente wurden nicht aufgezeichnet (von einem Vorgang werden nur die ersten { $limit } Elemente gespeichert).
}
operation-log-summary = { $count ->
    [one] { $count } Vorgang wird angezeigt.
   *[other] { $count } Vorgänge werden angezeigt, die neuesten zuerst.
}
operation-log-summary-filtered = { $total ->
    [one] Treffer: { $shown } von { $total } Vorgang.
   *[other] Treffer: { $shown } von { $total } Vorgängen.
}
operation-log-empty = Es wurden noch keine Vorgänge aufgezeichnet.
operation-log-no-match = Keine Vorgänge stimmen überein.
operation-log-export = Exportieren(&E)...
operation-log-export-title = Vorgangsprotokoll exportieren
operation-log-export-filter = Textdateien
operation-log-export-done = { $count ->
    [one] { $count } Vorgang nach { $path } exportiert.
   *[other] { $count } Vorgänge nach { $path } exportiert.
}
operation-log-export-failed = Der Export war nicht möglich: { $error }
undo-history-title = Rückgängig-Verlauf
undo-history-col-time = Zeit
undo-history-col-operation = Vorgang
undo-history-col-target = Ziel
undo-history-col-location = Speicherort
undo-history-col-status = Status
undo-history-status-ready = Kann rückgängig gemacht werden
undo-history-status-not-reversible = Kann nicht rückgängig gemacht werden
undo-history-status-blocked = Überschneidet sich mit einem neueren Vorgang
undo-history-more = { $first } (insgesamt { $count })
undo-history-empty = Keine Vorgänge zum Rückgängigmachen
undo-history-summary-none = Vorgänge zum Rückgängigmachen auswählen (Mehrfachauswahl möglich)
undo-history-summary-ready = { $count ->
    [one] Den { $count } ausgewählten Vorgang rückgängig machen
   *[other] Die { $count } ausgewählten Vorgänge rückgängig machen, die neuesten zuerst
}
undo-history-summary-not-reversible = „{ $operation }“ kann nicht rückgängig gemacht werden
undo-history-summary-blocked = Um „{ $operation }“ rückgängig zu machen, wählen Sie auch den neueren Vorgang „{ $by }“ aus, der dieselben Elemente geändert hat
undo-history-summary-blocked-irreversible = „{ $operation }“ kann nicht rückgängig gemacht werden, weil der neuere Vorgang „{ $by }“ nicht rückgängig gemacht werden kann
undo-history-button-undo = Rückgängig
virtual-trash-title = Virtueller Papierkorb
virtual-trash-col-time = Gelöscht
virtual-trash-col-name = Name
virtual-trash-col-location = Ursprünglicher Speicherort
virtual-trash-col-status = Status
virtual-trash-status-ready = Wiederherstellbar
virtual-trash-status-partial = Teilweise gelöscht
virtual-trash-status-unresolvable = Speicherort unbekannt
virtual-trash-status-unreadable = Eintrag nicht lesbar
virtual-trash-empty = Der virtuelle Papierkorb ist leer
virtual-trash-summary-none = Elemente auswählen (Mehrfachauswahl möglich)
virtual-trash-summary-ready = { $count ->
    [one] { $count } ausgewähltes Element am ursprünglichen Speicherort wiederherstellen
   *[other] { $count } ausgewählte Elemente am ursprünglichen Speicherort wiederherstellen
}
virtual-trash-summary-partial = { $count ->
    [one] { $count } ausgewähltes Element wiederherstellen. Teilweise gelöschte Ordner werden mit dem am ursprünglichen Speicherort verbliebenen Ordner zusammengeführt, und die Kopie im Papierkorb bleibt erhalten
   *[other] { $count } ausgewählte Elemente wiederherstellen. Teilweise gelöschte Ordner werden mit dem am ursprünglichen Speicherort verbliebenen Ordner zusammengeführt, und die Kopie im Papierkorb bleibt erhalten
}
virtual-trash-summary-unrestorable = { $count ->
    [one] { $count } der ausgewählten Elemente kann nicht wiederhergestellt werden, weil sein ursprünglicher Speicherort unbekannt ist (es kann weiterhin endgültig gelöscht werden)
   *[other] { $count } der ausgewählten Elemente können nicht wiederhergestellt werden, weil ihr ursprünglicher Speicherort unbekannt ist (sie können weiterhin endgültig gelöscht werden)
}
virtual-trash-button-restore = Wiederherstellen
virtual-trash-button-discard = Löschen
virtual-trash-button-empty = Alle leeren
virtual-trash-button-open-folder = Ordner öffnen
virtual-trash-error-restore-title = Wiederherstellen aus dem virtuellen Papierkorb nicht möglich: { $names }
notification-kind-info = Info
notification-kind-success = Erfolg
notification-kind-warning = Warnung
notification-kind-error = Fehler
finish-action-label = Nach Abschluss:
finish-action-none = Nichts tun
finish-action-sleep = Energiesparmodus
finish-action-hibernate = Ruhezustand
finish-action-shutdown = Herunterfahren
finish-action-countdown-title = Alle Aufträge abgeschlossen
finish-action-countdown =
    Alle Aufträge sind abgeschlossen. „{ $action }“ wird in { $seconds } s ausgeführt.
    Klicken Sie auf Abbrechen, um den Computer weiter zu verwenden.
finish-action-countdown-paused =
    Pausiert, solange ein Fenster auf Ihre Antwort wartet.
    „{ $action }“ wird { $seconds } s nach dem Schließen ausgeführt.
finish-action-execute-now = Jetzt ausführen
finish-action-failed = „{ $action }“ konnte nicht ausgeführt werden: { $detail }
finish-action-orphaned = Ein Fenster wurde geschlossen, während seine Aufträge noch liefen. Daher wurde die Abschlussaktion abgebrochen (NextFiler kann nicht mehr erkennen, wann diese Aufträge enden).
finish-action-unavailable = Die Abschlussaktion kann nicht festgelegt werden, weil ein Fenster geschlossen wurde, während seine Aufträge noch liefen. Starten Sie NextFiler neu, um sie wieder zu verwenden.
finish-action-cancelled-window-closed = Das Fenster mit dem Countdown wurde geschlossen, daher wurde „{ $action }“ abgebrochen.
job-list-title = Auftragsliste
job-list-col-operation = Vorgang
job-list-col-target = Ziel
job-list-col-submitted = Übermittelt
job-list-col-status = Status
job-list-status-queued = In Warteschlange
job-list-status-running = Wird ausgeführt
job-list-status-cancelling = Wird abgebrochen
job-list-summary = { $count ->
    [one] { $count } Auftrag wird ausgeführt oder wartet.
   *[other] { $count } Aufträge werden ausgeführt oder warten.
}
job-list-empty = Es werden keine Aufträge ausgeführt oder warten.
job-list-cancel-selected = Auftrag abbrechen
job-list-col-finished = Beendet
job-list-col-outcome = Ergebnis
job-list-completed-header = Abgeschlossene Aufträge (letzte { $count })
job-list-completed-empty = In dieser Sitzung wurden noch keine Aufträge abgeschlossen.
job-list-outcome-succeeded = Erfolgreich
job-list-outcome-incomplete = Unvollständig
job-list-outcome-failed = Fehlgeschlagen
job-list-outcome-cancelled = Abgebrochen
job-list-detail-unfinished = Nicht übertragene Elemente ({ $count }):
job-list-detail-unfinished-verify = Elemente mit Kopier- oder Überprüfungsproblemen ({ $count }):
job-list-detail-unfinished-verify-move = Elemente mit Verschiebe- oder Überprüfungsproblemen ({ $count }):
job-list-detail-more = … und { $count } weitere
