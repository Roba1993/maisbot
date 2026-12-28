# Test 2: eine GPUI-Oberfläche für Mac und Browser

Stand: 28.12.2026, Mac mit Apple Silicon. Wegwerf-Code, die KI-Antworten sind simuliert.

**Ergebnis: bestanden für Mac und Browser am Rechner.** Ein echtes Handy ist noch nicht getestet.

## Aufbau

- GPUI Kit 1.2.0 (Apache-2.0), Rust 1.99.1 stable, ohne Xcode
- Eine gemeinsame Ansicht in `src/lib.rs`, eigener Start nur für den Browser (WebAssembly über Trunk)
- Chat mit 300 Nachrichten, Markdown und simuliertem Antwortstrom
- Echter Diff aus Test 1, dazu ein künstlicher mit 20.000 Zeilen

## Ergebnisse

| Prüfung | Mac | Browser |
|---|---|---|
| Chat, Umlaute, Antwort läuft ein | ja | ja |
| Diff mit Farben, ein- und zweispaltig | ja | ja |
| Zeilenkommentar geht mit Datei, Zeile und Code in den Chat | ja | ja |
| Schmale Ansicht mit Reitern | ja | ja |
| Touch: Reiter, Wischen, Zeile und Feld antippen | nicht geprüft | ja, simuliert |

| Messwert im Browser | Wert |
|---|---|
| Scrollen bei 20.000 Zeilen, Fenster sichtbar | etwa 120 Bilder/s, längstes Bild 13 ms |
| 20.000 Zeilen laden, mit Farben | Oberfläche hängt 5,9 s |
| 20.000 Zeilen laden, ohne Syntaxfarben | längstes Bild 25 ms |
| Download | 19,5 MB, mit gzip 6,9 MB |

Die Mac-Version belegte als Debug-Build etwa 111 MB RAM. Der erste Build dauerte je Ziel rund 3,5 Minuten, danach etwa 17 s (Browser) und 2 s (Mac).

## Grenzen

- Kein echtes Handy: Bildschirmtastatur, Safari und Akku sind offen. GPUI schaltet die Tastatur beim Antippen eines Feldes frei, ob sie dort sauber erscheint, ist ungeprüft.
- Getestet nur im eingebauten Browser (Chromium, WebGPU). Safari, Firefox und WebGL2 fehlen.
- Die Mac-Version lief über den Testtreiber von GPUI Kit, nicht von Hand. Windows und Linux fehlen.
- GPUI Kit nennt Web selbst vor allem eine Vorführung und Mobil experimentell.
- Im Browser wird alles auf eine Zeichenfläche gemalt: Seitensuche und Vorleseprogramme funktionieren voraussichtlich nicht wie gewohnt.
- Fette Schrift fehlt, weil nur die normalen Schriftschnitte eingebunden sind.

## Für Version 1 gelernt

- Syntaxfarben bei großen Dateien im Browser abschalten oder auf dem Hub berechnen. Im Browser rechnet GPUI sie im selben Strang wie die Oberfläche.
- Auf schmalen Bildschirmen immer einspaltig anzeigen und Kommentare per Tipp auf die Zeile öffnen, weil es dort kein Überfahren mit der Maus gibt.
- Ein neues Kommentarfeld erst im nächsten Bild fokussieren, sonst nimmt der Diff den Fokus zurück.
- Symbole und Schriften selbst einbetten. Sonst lädt GPUI Kit die Symbole im Browser aus dem Internet.
- Ohne HTTPS gibt es außerhalb von localhost kein WebGPU. Der Hub braucht also HTTPS oder den Rückfall auf WebGL2.
