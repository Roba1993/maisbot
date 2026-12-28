# robos: Bauplan für Version 1

Stand: 28.12.2026. Grundlage sind unsere Absprachen sowie [Test 1](spike/test1/ERGEBNIS.md) und [Test 2](spike/test2/ERGEBNIS.md).
Mit **Vorschlag** markierte Punkte haben wir noch nicht besprochen.

## 1. Ziel

Du öffnest robos auf dem Mac oder im Browser, legst aus einem Ordner ein Projekt an und startest darin eine oder mehrere Sessions mit Claude Code oder Codex. Jede Session arbeitet in ihrer eigenen VM. Du siehst die Änderungen, kommentierst einzelne Zeilen und übernimmst das Ergebnis per Klick in deinen Ordner. Der gesamte Verlauf liegt auf der Synology.

**Version 1 ist fertig, wenn das alles im Alltag klappt:**

1. Zwei Sessions desselben Projekts laufen gleichzeitig, ohne sich zu stören.
2. Eine Session, die am Mac begonnen wurde, lässt sich im Browser weiterführen.
3. Nach einem Neustart von Hub, Mac oder VM geht keine abgeschlossene Antwort und keine Änderung daraus verloren.
4. Dein Ordner ändert sich nur, wenn du auf Übernehmen klickst.

**Nicht in Version 1:** lokale KIs, Chats ohne Projekt, Linux- und Windows-Runner, Push zu GitHub, Haupt-KI, Start aus Git-Issues, Tasks, Plugins, Handy-App.

## 2. Aufbau

```text
 Mac-App (GPUI)      Browser (GPUI als WebAssembly)
        \                 /
         \  HTTPS + WebSocket
          v             v
 Synology  Reverse Proxy mit öffentlichem Zertifikat
                    │
          ┌─────────▼─── ein Container ───────────┐
          │ Bereich "hub"                         │
          │ Oberfläche, Projekte, Verlauf, Git    │
          │              │ lokaler Socket         │
          │ Bereich "agents"                      │
          │ codex app-server, claude, Brücke      │
          └───────────────────▲───────────────────┘
                              │ Runner baut die Verbindung auf,
                              │ ebenfalls über den Reverse Proxy
 Mac      ┌───────────────────┴───────────────────┐
          │ Runner: startet, stoppt, begrenzt VMs │
          │  VM Session A   VM Session B   ...    │
          └───────────────────────────────────────┘
```

| Teil | Aufgabe | Sieht nicht |
|---|---|---|
| **Hub** | Anmeldung, Projekte, Verlauf, Git-Stände, Warteschlange, Verteilung | Abo-Logins |
| **Agents** | Führt Claude Code und Codex mit deinen Abos aus | Datenbank, Git-Speicher, andere Geräte |
| **Runner** | VMs verwalten, Ordner einlesen, Änderungen zurückschreiben | Abo-Logins |
| **VM** | Befehle und Dateien einer Session | Logins, deine Ordner, andere VMs |
| **App** | Anzeige und Bedienung | Abo-Logins |

Der Runner verbindet sich zum Hub, nie umgekehrt. So braucht der Mac keinen offenen Port.

**Ein Container, zwei getrennte Bereiche:** Du startest genau einen Container mit einem Datenordner. Darin laufen Hub und Agents als zwei verschiedene Linux-Benutzer. Die Agents können Datenbank, Git-Speicher und Schlüssel des Hubs nicht lesen, der Hub nicht die Abo-Logins. Ein kleines Startprogramm überwacht beide und startet sie bei einem Absturz neu.

## 3. Wie eine Nachricht abläuft

1. Du schickst eine Nachricht. Der Hub speichert sie und prüft, ob ein Platz für Agenten und VMs frei ist. Sonst wartet sie sichtbar in der Schlange.
2. Der Runner startet die VM der Session oder weckt sie auf.
3. Der Hub gibt die Nachricht an den Bereich "agents". Codex oder Claude denkt dort und schickt jeden Werkzeugaufruf über Brücke, Hub und Runner in genau diese VM.
4. Text, Werkzeugaufrufe und Status laufen live in alle offenen Fenster.
5. Nach jeder Antwort sichert der Hub den Stand der VM als Git-Stand, auch wenn die KI nichts committet hat.
6. Du siehst den Diff. Zeilenkommentare gehen gesammelt oder einzeln als nächste Nachricht an die KI.

### Anbindung der Agenten

- **Codex:** ein dauerhafter `codex app-server` für alle Sessions. Der Hub meldet jede VM mit `environment/add` an, Chats laufen über `thread/start` und `thread/resume`. In der VM läuft `codex exec-server`. Der lokale Ausführungsort bleibt abgeschaltet.
- **Claude Code:** ein Prozess je aktiver Session, eigene Werkzeuge aus. Ersatz sind die MCP-Werkzeuge der Brücke: Befehl ausführen, Lesen, Schreiben, Ändern, dazu neu Suchen und Hintergrundbefehle. Fortsetzen über `--resume`.
- **Projektregeln:** Codex liest `AGENTS.md` aus der VM, soweit Meilenstein 6 das bestätigt. Bei Claude liest robos `CLAUDE.md` aus der VM und gibt sie als Text mit. Hooks, Skills und MCP-Server aus dem Repo werden in Version 1 **nicht** ausgeführt, weil sie sonst neben deinen Logins laufen würden.

## 4. Daten

**Vorschlag:** SQLite für alles Strukturierte, normale Git-Repos auf der Platte für den Code. Beides liegt in einem Ordner der Synology und ist damit einfach zu sichern.

| Tabelle | Inhalt |
|---|---|
| `logins` | Passkeys, Wiederherstellungscodes als Hash, angemeldete Browser |
| `devices` | Gerät, Schlüssel, zuletzt gesehen, Grenzen für VMs, CPU und RAM |
| `projects` | Name, Quelle, erlaubte Geräte, VM-Abbild, Netzregeln |
| `sessions` | Projekt, Gerät, KI, Modell, Branch, Status, Chat-Kennung beim Agenten |
| `events` | Fortlaufender Verlauf: Nachrichten, Werkzeugaufrufe, Status, Fehler |
| `snapshots` | Git-Stand nach jeder Antwort |
| `comments` | Datei, Seite, Zeile, Stand, Text, gesendet oder offen |
| `applies` | Was wann in welchen Ordner übernommen wurde |

`events` wird nur ergänzt. Jedes Ereignis hat eine laufende Nummer. Ein Fenster, das kurz offline war, fragt einfach ab der letzten bekannten Nummer weiter.

## 5. Ordner und Git

**Einlesen**
- Ist der Ordner ein Git-Repo, übernimmt der Hub die Historie. Noch nicht committete Änderungen kommen als eigener Stand dazu.
- Sonst legt der Hub intern ein Git-Repo an. In deinem Ordner entsteht nichts.
- `.gitignore` gilt. Dateien, die nach Geheimnissen aussehen (`.env`, Schlüssel), bleiben draußen und werden dir gezeigt.
- Du siehst Anzahl und Größe, bevor etwas übertragen wird.

**Übernehmen**
1. Du siehst genau, welche Dateien geändert, angelegt oder gelöscht werden.
2. Der Runner vergleicht mit dem Stand beim Einlesen. Hast du dieselbe Stelle inzwischen selbst geändert, wird nichts überschrieben, sondern ein Konflikt gezeigt.
3. Der Runner sichert die betroffenen Dateien und schreibt erst dann. Die letzte Übernahme lässt sich rückgängig machen.
4. Pfade außerhalb des Ordners und Verknüpfungen nach außen werden abgelehnt.

robos committet in deinem echten Repo nicht. Pushes gibt es in Version 1 gar nicht.

## 6. VMs

- Eine VM je Session, gestartet aus einem Snapshot des Projektabbilds. Im Test dauerte das etwa 0,4 s.
- **Vorschlag, Standardwerte:** 2 CPUs und 2 GB RAM je VM, höchstens 4 laufende VMs auf dem Mac, 8 gleichzeitige Agenten auf dem Hub. Alles einstellbar.
- **Vorschlag:** Nach 15 Minuten Ruhe wird die VM angehalten und bei der nächsten Nachricht geweckt.
- Verliert der Runner den Hub länger als 5 Minuten (**Vorschlag**), hält er seine VMs an.
- **Internet:** in den VMs offen, pro Projekt abschaltbar oder auf bestimmte Adressen begrenzbar. Dein Heimnetz, der Mac selbst und andere VMs sind immer gesperrt. Folge: Bösartiger Code in einem Projekt könnte dessen Dateien ins Internet schicken. Deine Logins und Ordner erreicht er nicht. Bevor später fremde Git-Issues Läufe starten, wird der Zugang für diese Läufe wieder enger.
- microsandbox steckt hinter einer eigenen Schnittstelle und bleibt austauschbar.

## 7. Sicherheit

**Grundsatz:** Der Code im Projekt gilt als nicht vertrauenswürdig, auch wenn er heute von dir stammt. Später kommen Aufträge aus Git-Issues.

- Abo-Logins liegen nur im Bereich "agents". Du meldest dich dort selbst an.
- Jede Session bekommt einen eigenen, kurzlebigen Schlüssel, der nur für ihre VM gilt.
- Der Container läuft nicht privilegiert und ohne Zugriff auf Docker. Nur das Startprogramm beginnt als Root, Hub und Agents laufen ohne Root-Rechte.

### Öffentlicher Zugang

robos ist über deine eigene Adresse aus dem Internet erreichbar, mit öffentlichem Zertifikat am Reverse Proxy der Synology. Wer hineinkommt, steuert KIs und sieht deinen Code. Deshalb gilt:

- **Anmeldung nur mit Passkey**, also Touch ID, Face ID oder Sicherheitsschlüssel. Es gibt kein Passwort, das man erraten oder abfischen kann. Grundlage ist die fertige Bibliothek `webauthn-rs`.
- **Ersteinrichtung** nur mit einem Einmalcode aus dem Container-Protokoll. Danach ist die Registrierung geschlossen. Weitere Passkeys fügst du angemeldet hinzu.
- **Ausgesperrt?** Dafür gibt es Wiederherstellungscodes zum Ausdrucken und einen Befehl im Container.
- **Vor der Anmeldung** ist nur die Anmeldeseite erreichbar. Alles andere, auch jede WebSocket-Verbindung, verlangt eine gültige Anmeldung.
- **Mac-App und Runner** bekommen keine Kopie deines Passkeys. Du bestätigst sie einmal im Browser, danach hat jedes Gerät einen eigenen Schlüssel, den du einzeln sperren kannst.
- **Heikle Aktionen** verlangen den Passkey erneut: neues Gerät, neuer Passkey, geänderte KI-Logins. Später gilt das auch für Pushes.
- **Bremse und Protokoll:** Fehlversuche werden gebremst. Jede Anmeldung steht mit Zeit, Gerät und Adresse im Protokoll.
- **Prüfung vor der Freigabe:** Erst nach bestandenem Meilenstein 7 wird die Adresse öffentlich.

**Einstellungen am Reverse Proxy:** WebSocket-Header einschalten, HTTP auf HTTPS umleiten und HSTS aktivieren. robos hält die Verbindungen mit Lebenszeichen offen und vertraut Adressangaben nur vom Proxy. Der Container-Port selbst wird nicht im Router freigegeben.

Passkeys hängen fest an der Adresse. Wähle sie deshalb vor der Einrichtung endgültig, zum Beispiel `robos.deine-domain.de`. Auch zu Hause öffnest du robos über diese Adresse.

**Restrisiko:** Die Agenten selbst laufen neben deinen Logins. Nach unserem Stand haben sie dort kein Werkzeug, mit dem sie Dateien des Containers lesen könnten. Diese Grenze bekommt eigene automatische Tests, die bei jedem Update von Claude Code oder Codex laufen.

**Abos:** Dass ein eigenes Programm Claude Code mit deinem Abo steuert, ist nicht eindeutig geregelt. Falls sich das ändert, lässt sich der Zugang auf einen API-Schlüssel umstellen, mit Kosten je Nutzung.

## 8. Oberfläche

| Bereich | Inhalt |
|---|---|
| **Links** | Projekte und Sessions mit Status: arbeitet, wartet, fertig, Fehler |
| **Mitte** | Chat mit einlaufender Antwort, Werkzeugaufrufe zugeklappt, Stopp-Knopf |
| **Rechts** | Dateien und Diff: letzte Antwort, gesamte Session oder zwei frei gewählte Stände |
| **Einstellungen** | Geräte, Grenzen, Netzregeln, KI-Logins, Verbrauch |

Auf schmalen Bildschirmen werden daraus Reiter. Aus Test 2 übernehmen wir:

- Syntaxfarben im Browser nur bis zu einer Größengrenze, sonst hängt die Oberfläche.
- Schmal immer einspaltig, Kommentar durch Antippen der Zeile.
- Schriften und Symbole selbst ausliefern, auch die fetten Schnitte.

## 9. Code und Technik

```text
robos/
├── crates/
│   ├── protocol/   Nachrichten zwischen App, Hub, Runner und Brücke
│   ├── hub/        Server mit Datenbank, Git und Verteilung (axum, SQLite)
│   ├── bridge/     Anbindung von Codex und Claude im Bereich "agents"
│   ├── runner/     Programm auf dem Mac
│   ├── vm/         Schnittstelle zu microsandbox
│   └── ui/         GPUI-Oberfläche für Mac und Browser
├── deploy/         Ein Dockerfile und eine Compose-Datei
└── spike/          Wegwerf-Tests, bleiben als Nachweis
```

- Durchgehend Rust. `protocol` hängt von keinem anderen Teil ab und hat eine Versionsnummer, damit alte Runner sauber abgewiesen werden.
- **Ein Image für x86:** Auf deinem Mac ist kein Docker installiert. Ich baue die Linux-Programme deshalb auf dem Mac. Das Image entsteht im Container Manager deiner Synology (DSM 7.2) als Projekt.
- Versionen von microsandbox, Codex, Claude Code und GPUI Kit sind fest eingetragen. Aktualisiert wird bewusst und mit Tests.
- **Lizenz: GPL-3.0.** Damit dürfen wir Code aus Zed und OxideTerm übernehmen, mit Nennung der Herkunft. Den Quellcode offenlegen müssen wir erst, wenn wir robos an andere weitergeben.

## 10. Meilensteine

Jeder Meilenstein endet mit etwas, das du selbst ausprobieren kannst. Die Reihenfolge holt die größten Risiken nach vorn.

| Nr. | Ergebnis | Fertig, wenn |
|---|---|---|
| **1. Durchstich** | Der eine Container auf der Synology, Runner auf dem Mac, Eingabe noch über die Kommandozeile | Codex und Claude auf der Synology ändern Code in einer VM auf dem Mac. Verzögerung je Aufruf ist gemessen. |
| **2. Verlauf und Neustart** | Datenbank, Ereignisse, Fortsetzen, Git-Stand nach jeder Antwort | Hub, Runner und VM werden mitten in der Arbeit beendet. Danach geht es ohne Verlust abgeschlossener Antworten weiter. |
| **3. Oberfläche** | Projekte, Sessions und Chat auf Mac und im Browser | Du beginnst am Mac und machst im Browser weiter. |
| **4. Code und Feedback** | Dateien, Diff zwischen Ständen, Zeilenkommentare | Ein Kommentar führt zu einer neuen Änderung, die du sofort siehst. |
| **5. Ordner** | Einlesen, Übernehmen, Konflikte, Rückgängig | Eigene Änderungen im Ordner gehen in keinem Testfall verloren. |
| **6. Alltag** | Grenzen, Warteschlange, Verbrauch, Fehlermeldungen, Sicherung, Autostart, Projektregeln | Du arbeitest eine Woche damit im Heimnetz an einem echten Projekt. |
| **7. Schutz** | Passkey, Kopplung, Reverse Proxy, Netzregeln, Sitzungsschlüssel | Tests belegen: Ohne Anmeldung ist nur die Anmeldeseite erreichbar. Ein Agent liest keine Logins. Eine VM erreicht weder Heimnetz noch andere VMs. |

Der Schutz kommt auf Wunsch zuletzt (entschieden am 28.12.2026). Bis Meilenstein 7 fertig ist, läuft robos nur im Heimnetz und mit einem einfachen Gerätecode als Übergangsschutz. Bis Meilenstein 6 nur mit Testprojekten.

**Stand Meilenstein 1 (2026-12-28):** Die ganze Kette läuft auf dem Mac, auch mit dem fertigen Container in einer Test-VM. Offen ist nur die Synology selbst: Start, beide Logins und die Verzögerung im Heimnetz. Anleitung: `deploy/README.md`.

- Beide KIs haben die Aufgabe aus Test 1 gelöst, die versteckten Tests bestehen 8 von 8. Rückfragen im selben Chat funktionieren.
- Ein kleinster Aufruf vom Hub in die VM und zurück dauert im Mittel 18 bis 20 ms, ohne Heimnetz dazwischen.
- Codex bekommt standardmäßig die verbundenen Apps des ChatGPT-Kontos. robos schaltet sie, Plugins, Browser und Websuche ab. Bei jedem Codex-Update die Werkzeugliste neu prüfen.
- Codex behält eine VM-Verbindung unter ihrer Kennung. Deshalb bekommt jede Runde eine neue Kennung.

**Stand Meilenstein 2 (2026-12-28):** Verlauf, Sessions und Dateistände liegen dauerhaft im Hub (`data/hub/robos.db`, `data/hub/files`).

- Eine Aufgabe läuft weiter, auch wenn der Client weg ist. Weitere Nachrichten an dieselbe Session warten, bis sie an der Reihe sind.
- Mit beiden KIs geprüft: Hub, Agenten, Runner und VM mitten in der Arbeit beendet, VM ganz gelöscht, Aufgabe gestoppt. Abgeschlossene Antworten, Chat und gesicherte Dateien blieben erhalten.
- Wird der Hub oder der Agentenbereich beendet, gilt die laufende Aufgabe als unterbrochen und wird nicht von selbst wiederholt. Wartende Nachrichten starten danach von selbst.
- Fällt nur der Runner oder die VM kurz aus, arbeitet die KI nach bis zu 60 Sekunden Wartezeit weiter. Der gerade laufende Befehl schlägt fehl.
- Nach jeder Aufgabe sichert der Hub alle Dateien samt Branches und Tags. Nicht gesichert werden Dateien aus `.gitignore` und Git-Repos innerhalb des Projekts, Letztere werden im Verlauf genannt.
- Noch nicht umgesetzt: Projekte als eigene Ebene über den Sessions (kommt mit der Oberfläche), Aufräumen alter Stände, Grenze für gleichzeitige Agenten (Meilenstein 6).

## 11. Größte Risiken

| Risiko | Wann geklärt | Ausweg |
|---|---|---|
| Netzwerk zwischen Synology und Mac macht Agenten langsam | Meilenstein 1 | Aufrufe bündeln, notfalls Agenten auf dem Mac ausführen |
| CPU oder Kernel der DS716+ sind zu alt für Claude Code oder Codex | Meilenstein 1, auf nachgebildeter CPU ohne AVX bestanden, am Gerät offen | Container auf ein anderes Gerät legen |
| Lücke in robos ist aus dem Internet angreifbar | Meilenstein 7, dann laufend | Wenig Fläche vor der Anmeldung, Updates, notfalls Zugang wieder auf VPN beschränken |
| microsandbox ist noch Beta | laufend | Austausch hinter der Schnittstelle `vm` |
| Codex-Schnittstelle für VMs ist als experimentell markiert | bei jedem Update | Version festhalten, eigene Werkzeuge wie bei Claude |
| Lange Claude-Sessions sind mit ersetzten Werkzeugen schlechter | Meilenstein 6 | Claude in der VM ausführen, mit eigenem Schutz für den Login |
| Handy im Browser funktioniert nicht gut genug | nach Meilenstein 3 | Handy zunächst nur zum Lesen, App später |

## 12. Entschieden und noch offen

**Entschieden am 28.12.2026:** ein einziger Container, offenes Internet in den VMs, öffentlicher Zugang über den Reverse Proxy der Synology, Lizenz GPL-3.0. Die Synology hat DSM 7.2, eine x86-CPU und den Container Manager.

**Noch offen:**

1. **Synology:** Es ist eine DS716+ (Celeron N3150, kein AVX). Claude Code 2.1.352 und Codex 0.180.0 laufen auf einer nachgebildeten CPU ohne AVX. Offen ist der Test am Gerät selbst (Kernel, Tempo, Speicher). Notfalls läuft der Container woanders.
2. **Adresse:** Unter welcher Domain soll robos laufen? Nötig ab Meilenstein 7.
