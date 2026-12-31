# maisbot: Bauplan für Version 1

Stand: 28.12.2026. Grundlage sind unsere Absprachen sowie zwei Vorversuche (Test 1: Agenten außerhalb der VM, Test 2: GPUI im Browser; beide bestanden, Code nur noch im Git-Verlauf).
Mit **Vorschlag** markierte Punkte haben wir noch nicht besprochen.

## 1. Ziel

Maisbot ist ein eigenständiges Open-Source-Projekt. Es besteht aus einem Server, beliebig vielen Geräten und einer Oberfläche und setzt keine bestimmte Hardware voraus.

Du öffnest Maisbot als App oder im Browser, legst aus einem Ordner ein Projekt an und legst darin eine oder mehrere VMs an, in denen Claude Code, Codex oder eigene Modelle in Chats arbeiten. Du siehst die Änderungen, kommentierst einzelne Zeilen und übernimmst das Ergebnis per Klick in deinen Ordner. Der gesamte Verlauf liegt auf dem Server.

**Version 1 ist fertig, wenn das alles im Alltag klappt:**

1. Zwei VMs desselben Projekts laufen gleichzeitig, ohne sich zu stören.
2. Ein Chat, der in der App begonnen wurde, lässt sich im Browser weiterführen.
3. Nach einem Neustart von Hub, Gerät oder VM geht keine abgeschlossene Antwort und keine Änderung daraus verloren.
4. Dein Ordner ändert sich nur, wenn du auf Übernehmen klickst.

**Nicht in Version 1:** Linux- und Windows-Runner, Handy-App. Tasks und Pushes kamen später dazu, siehe Abschnitte 20 und 23. MCP, Plugins und eigene, auch lokale KIs kamen am 29.12.2026 auf Wunsch dazu, siehe Abschnitte 13 und 16. Damit gehen auch eine einfache Haupt-KI und der Start aus Git-Issues.

## 2. Aufbau

```text
 App (GPUI)          Browser (GPUI als WebAssembly)
        \                 /
         \  HTTPS + WebSocket
          v             v
 Server    Reverse Proxy mit öffentlichem Zertifikat
                    │
          ┌─────────▼─── ein Container ───────────┐
          │ Bereich "hub"                         │
          │ Oberfläche, Projekte, Verlauf         │
          │              │ lokaler Socket         │
          │ Bereich "agents"                      │
          │ codex app-server, claude, Brücke      │
          └───────────────────▲───────────────────┘
                              │ Runner baut die Verbindung auf,
                              │ ebenfalls über den Reverse Proxy
 Geräte   ┌───────────────────┴───────────────────┐
          │ Runner: startet, stoppt, begrenzt VMs │
          │  VM A           VM B           ...    │
          └───────────────────────────────────────┘
```

| Teil | Aufgabe | Sieht nicht |
|---|---|---|
| **Hub** | Anmeldung, Projekte, Verlauf, Warteschlange, Verteilung | Abo-Logins |
| **Agents** | Führt den eigenen Agenten sowie Claude Code und Codex mit deinen Abos aus | Datenbank, andere Geräte |
| **Runner** | VMs verwalten, Ordner einlesen, Änderungen zurückschreiben | Abo-Logins |
| **VM** | Befehle und Dateien ihrer Chats | Logins, deine Ordner, andere VMs |
| **App** | Anzeige und Bedienung | Abo-Logins |

Der Runner verbindet sich zum Hub, nie umgekehrt. So braucht kein Gerät einen offenen Port.

**Mehrere Geräte:** An einem Server hängen beliebig viele Runner. Eine neue VM bekommt das verbundene Gerät mit den wenigsten VMs oder das, das du beim Anlegen wählst. Später lässt sie sich auf ein anderes Gerät verschieben: Chats und Dateien kommen mit, die alte VM wird gelöscht. Zurück bleiben Dateien aus `.gitignore` und laufende Programme. Projekte vom Typ „Nur Chat“ haben keine Dateien und keine VM und brauchen deshalb kein Gerät. Das gilt auch für Chats ohne Projekt.

**Mehrere Benutzer:** Projekte und Geräte gehören einem Benutzer. Rechte hängen an der Mitgliedschaft im Projekt und werden bei jeder Anfrage geprüft. Teilen von Projekten und Geräten baut später darauf auf.

**Mehrere Hubs:** Version 1 bereitet das nur vor: Kennungen sind weltweit eindeutig, und jedes Projekt kennt seinen Herkunfts-Hub. Der Abgleich zwischen Hubs kommt danach.

**Ein Container, zwei getrennte Bereiche:** Du startest genau einen Container mit einem Datenordner. Darin laufen Hub und Agents als zwei verschiedene Linux-Benutzer. Die Agents können Datenbank und Schlüssel des Hubs nicht lesen, der Hub nicht die Abo-Logins. Ein kleines Startprogramm überwacht beide und startet sie bei einem Absturz neu.

## 3. Wie eine Nachricht abläuft

1. Du schickst eine Nachricht. Der Hub speichert sie und prüft, ob ein Platz für Agenten und VMs frei ist. Sonst wartet sie sichtbar in der Schlange.
2. Der Runner startet die VM oder weckt sie auf.
3. Der Hub gibt die Nachricht an den Bereich "agents". Codex oder Claude denkt dort und schickt jeden Werkzeugaufruf über Brücke, Hub und Runner in genau diese VM.
4. Text, Werkzeugaufrufe und Status laufen live in alle offenen Fenster.
5. Nach jeder Antwort hält Maisbot den Stand der Dateien in der VM als Git-Stand fest, auch wenn die KI nichts committet hat.
6. Du siehst den Diff. Zeilenkommentare gehen gesammelt oder einzeln als nächste Nachricht an die KI.

### Anbindung der Agenten

- **Gleiche Werkzeuge für alle:** Der eigene Agent, Claude Code und Codex bekommen dieselben Werkzeuge aus einer Hand, siehe Abschnitt 26.
- **Codex:** ein dauerhafter `codex app-server` für alle Chats, eigene Werkzeuge aus. Chats laufen über `thread/start` und `thread/resume`.
- **Claude Code:** ein Prozess je aktivem Chat, eigene Werkzeuge aus. Fortsetzen über `--resume`.
- **Projektregeln:** Maisbot liest `AGENTS.md` oder `CLAUDE.md` aus den Dateien des Projekts und gibt sie jeder KI als Text mit. Hooks und MCP-Server aus dem Repo werden in Version 1 **nicht** ausgeführt, weil sie sonst neben deinen Logins laufen würden.

## 4. Daten

Verlauf und Verwaltung liegen in SQLite auf dem Server. **Projektdateien liegen auf dem Hub und in der VM:** Der Hub hält je Projekt ein Git-Repo, jede VM arbeitet mit einer Kopie. Änderungen gehen schon während der Arbeit kurz nach jeder Änderung an den Hub, nach jeder Antwort entsteht ein fester Stand. Dateien und Diffs zeigt der Hub deshalb ohne den Runner.

Folgen: Ist ein Gerät aus oder eine VM gelöscht, bleibt der letzte abgeglichene Stand erhalten und lässt sich in einer neuen VM wiederherstellen. Nicht abgeglichen werden Dateien aus `.gitignore`.

| Tabelle | Inhalt |
|---|---|
| `users` | Benutzer |
| `members` | Wer in welchem Projekt was darf |
| `logins` | Passkeys, Wiederherstellungscodes als Hash, angemeldete Browser |
| `devices` | Besitzer, Gerät, Schlüssel, zuletzt gesehen, Grenzen für VMs, CPU und RAM |
| `projects` | Besitzer, Herkunfts-Hub, Name, Quelle, erlaubte Geräte, VM-Abbild, Netzregeln |
| `sessions` | Eine VM mit ihren Dateien, der Planer eines Projekts oder ein Chat ohne VM: Projekt, Gerät, Name, Archiv |
| `chats` | Die Chats einer `session` mit Titel; `turns`, `events` und die Chat-Kennung beim Agenten gehören zu einem davon |
| `tasks` | Aufgaben, jede mit ihrer VM und, sobald sie läuft, ihrem Chat |
| `events` | Fortlaufender Verlauf: Nachrichten, Werkzeugaufrufe, Status, Fehler |
| `states` | Nummer und Git-Kennung des Dateistands nach jeder Antwort |
| `comments` | Datei, Seite, Zeile, Stand, Text, gesendet oder offen |
| `applies` | Was wann in welchen Ordner übernommen wurde |

`events` wird nur ergänzt. Jedes Ereignis hat eine laufende Nummer. Ein Fenster, das kurz offline war, fragt einfach ab der letzten bekannten Nummer weiter.

## 5. Ordner und Git

**Einlesen**
- Ist der Ordner ein Git-Repo, übernimmt Maisbot die Historie in die VM. Noch nicht committete Änderungen kommen als eigener Stand dazu.
- Sonst legt Maisbot in der VM ein Git-Repo an. In deinem Ordner entsteht nichts.
- `.gitignore` gilt. Dateien, die nach Geheimnissen aussehen (`.env`, Schlüssel), bleiben draußen und werden dir gezeigt.
- Du siehst Anzahl und Größe, bevor etwas übertragen wird.

**Übernehmen**
1. Du siehst genau, welche Dateien geändert, angelegt oder gelöscht werden.
2. Der Runner vergleicht mit dem Stand beim Einlesen. Hast du dieselbe Stelle inzwischen selbst geändert, wird nichts überschrieben, sondern ein Konflikt gezeigt.
3. Der Runner sichert die betroffenen Dateien und schreibt erst dann. Die letzte Übernahme lässt sich rückgängig machen.
4. Pfade außerhalb des Ordners und Verknüpfungen nach außen werden abgelehnt.

Maisbot committet in deinem echten Ordner nicht. Auf einen Git-Server pusht nur der Hub, siehe Abschnitt 23.

## 6. VMs

- Eine VM für alle Chats einer `session`, gestartet aus einem Snapshot des Projektabbilds. Im Test dauerte das etwa 0,4 s.
- **Vorschlag, Standardwerte:** 2 CPUs und 2 GB RAM je VM, höchstens 4 laufende VMs je Gerät, 8 gleichzeitige Agenten auf dem Hub. Alles einstellbar.
- Eine VM läuft weiter, bis der Runner endet oder eine andere ihren Platz braucht. Dann weicht die am längsten unbenutzte, in der weder ein Befehl noch ein Dienst oder Server läuft. Gibt es keine solche, wartet die neue Aufgabe und sagt das im Chat.
- **Internet:** in den VMs offen, pro Projekt und pro VM abschaltbar oder auf bestimmte Adressen begrenzbar. Das lokale Netz ist gesperrt und lässt sich ebenso freigeben. Ein Wechsel gilt auch für vorhandene VMs, siehe Abschnitt 25. Das Gerät selbst und andere VMs sind immer gesperrt. Folge: Bösartiger Code in einem Projekt könnte dessen Dateien ins Internet schicken. Deine Logins und Ordner erreicht er nicht. Bevor später fremde Git-Issues Läufe starten, wird der Zugang für diese Läufe wieder enger.
- **Browser:** Jede VM hat einen eigenen Browser. Die KI bedient ihn über Werkzeuge, du siehst ihn in der Oberfläche und kannst selbst klicken und tippen.
- **Port-Vorschau:** Ein Webserver in der VM ist über den Hub erreichbar. Maisbot findet den Port selbst; der Knopf zeigt, ob ein Webserver läuft. Sein Inhalt gilt als fremd und läuft deshalb unter einem anderen Ursprung als die Oberfläche, ohne Zugriff auf deren Anmeldung.
- **Stoppen:** Der Nutzer kann eine VM jederzeit stoppen, auch mitten in der Arbeit der KI. Deren Dateistand wird vorher
  gesichert. Die VM startet erst wieder, wenn sie gebraucht wird oder der Nutzer sie startet, und dann mit ihren Diensten. Auch ein Neustart des Geräts weckt sie nicht.
- **Mehrere Chats:** Eine neue VM fängt bei null an. Am Hub von Maisbot gemessen dauert der erste Bau darin gut 2 Minuten, der
  nächste in derselben VM 17 Sekunden. Deshalb teilen sich mehrere Chats eine VM, siehe Abschnitt 20.
- microsandbox steckt hinter einer eigenen Schnittstelle und bleibt austauschbar.

## 7. Sicherheit

**Grundsatz:** Der Code im Projekt gilt als nicht vertrauenswürdig, auch wenn er heute von dir stammt. Später kommen Aufträge aus Git-Issues.

- Abo-Logins liegen nur im Bereich "agents". Du meldest dich dort selbst an.
- Jede Session bekommt einen eigenen, kurzlebigen Schlüssel, der nur für ihre VM gilt.
- Der Container läuft nicht privilegiert und ohne Zugriff auf Docker. Nur das Startprogramm beginnt als Root, Hub und Agents laufen ohne Root-Rechte.

### Öffentlicher Zugang

Maisbot ist über deine eigene Adresse aus dem Internet erreichbar, mit öffentlichem Zertifikat an einem vorgeschalteten Reverse Proxy. Wer hineinkommt, steuert KIs und sieht deinen Code. Deshalb gilt:

- **Anmeldung nur mit Passkey**, also Touch ID, Face ID oder Sicherheitsschlüssel. Es gibt kein Passwort, das man erraten oder abfischen kann. Grundlage ist die fertige Bibliothek `webauthn-rs`.
- **Ersteinrichtung** nur mit einem Einmalcode aus dem Container-Protokoll. Danach ist die Registrierung geschlossen. Weitere Passkeys fügst du angemeldet hinzu.
- **Ausgesperrt?** Dafür gibt es Wiederherstellungscodes zum Ausdrucken und einen Befehl im Container.
- **Vor der Anmeldung** ist nur die Anmeldeseite erreichbar. Alles andere, auch jede WebSocket-Verbindung, verlangt eine gültige Anmeldung.
- **App und Runner** bekommen keine Kopie deines Passkeys. Du bestätigst sie einmal im Browser, danach hat jedes Gerät einen eigenen Schlüssel, den du einzeln sperren kannst.
- **Heikle Aktionen** verlangen den Passkey erneut: neues Gerät, neuer Passkey, geänderte KI-Logins und Zugänge zu Git-Servern. Vor jedem Push fragt Maisbot nach, verlangt aber keinen Passkey.
- **Bremse und Protokoll:** Fehlversuche werden gebremst. Jede Anmeldung steht mit Zeit, Gerät und Adresse im Protokoll.
- **Prüfung vor der Freigabe:** Erst nach bestandenem Meilenstein 7 wird die Adresse öffentlich.

**Einstellungen am Reverse Proxy:** WebSocket-Header einschalten, HTTP auf HTTPS umleiten und HSTS aktivieren. Maisbot hält die Verbindungen mit Lebenszeichen offen und vertraut Adressangaben nur vom Proxy. Der Container-Port selbst wird nicht im Router freigegeben.

Passkeys hängen fest an der Adresse. Wähle sie deshalb vor der Einrichtung endgültig, zum Beispiel `maisbot.deine-domain.de`. Auch zu Hause öffnest du Maisbot über diese Adresse.

**Restrisiko:** Die Agenten selbst laufen neben deinen Logins. Sie haben dort kein Werkzeug, mit dem sie Dateien des Containers lesen könnten. Das prüft `maisbot-bridge check` bei jedem Bau des Containers: Ein nachgestelltes Modell verlangt von beiden Programmen eine Datei des Servers und Arbeit in der VM, bei Codex mit jedem Modell. Kennt eine neue Version unbekannte Werkzeuge, bricht der Bau ab. Bietet Claude Code im Betrieb eigene Werkzeuge an, beendet Maisbot die Aufgabe.

**Abos:** Dass ein eigenes Programm Claude Code mit deinem Abo steuert, ist nicht eindeutig geregelt. Falls sich das ändert, lässt sich der Zugang auf die Anthropic Console oder einen API-Schlüssel umstellen, mit Kosten je Nutzung. Deshalb bietet Maisbot keine eigene Claude-Anmeldung an, sondern zeigt die des unveränderten Claude Code.

## 8. Oberfläche

Links steht eine Seitenleiste als Baum: Projekte, darin der Planer und die VMs, in jeder VM ihre geplanten Aufgaben und ihre Chats, zuletzt benutzte oben. Was gerade läuft, steht vor allem anderen; ab fünf Chats kommt „Alle N Chats“. Ein grüner Punkt heißt, dass die VM läuft, ein leerer, dass sie aus ist. Vor jedem Chat hat der Status einen festen Platz: arbeitet, geplant, fragt, neu, Fehler. Rechts steht sein Alter; unter der Maus kommen dort die Knöpfe. Zugeklappt spricht eine Zeile für alles darin. Das Wort „Session“ gibt es nur noch im Code. Ganz oben stehen das Logo und rechts davon die Einstellungen, ganz unten, wie viele VMs laufen oder was fehlt (zum Beispiel „Kein Gerät verbunden“); ein Klick darauf zeigt alle Geräte mit ihren VMs und deren Auslastung. Der Name eines Geräts steht nur dann bei einer VM, wenn es mehrere gibt. Rechts daneben ist immer genau eine Ansicht offen, darüber auf jeder Seite dieselbe Leiste: links die Tabs, rechts Projekt, VM und Chat. Auf dem Mac liegen die Knöpfe des Fensters in dieser Leiste, damit das ganze Fenster die Farben der App hat. Die Tabs füllen die Leiste in der Höhe, feine Linien trennen sie, und der offene hat die Farbe seiner Ansicht und geht ohne Linie in sie über. Die Tabs gehören zur VM und bleiben beim Wechsel zwischen ihren Chats:

| Tab | Inhalt |
|---|---|
| **Chat** | Eigene Nachrichten rechts, die KI links. Text und Schritte erscheinen live. Schritte sind kurze Zeilen ohne Kästen: Änderungen an Dateien stehen immer einzeln da, mit der Zahl der Zeilen, alles andere zusammengefasst („3 Dateien gelesen, 1 Befehl"). Aufgeklappt zeigt ein Schritt Befehl, Änderung und Ausgabe. Kopieren und Vorlesen gibt es einmal am Ende der Antwort, mit Dauer und Tokens. Hat eine Antwort Dateien geändert, steht dort auch „3 Dateien geändert“; ein Klick zeigt genau diese Änderungen. Links auf einen Server in der VM (localhost) öffnen im Browser der VM. Stopp-Knopf; angefangener Text bleibt erhalten |
| **Dateien** | Baum in den Farben von Git und offene Dateien als Tabs, in denen man gleich schreiben kann; ⌘S oder das Symbol speichert in die VM. Balken neben den Zeilen zeigen, was neu, geändert oder gelöscht ist; ein Klick neben eine Zeile zeigt, was dort stand, nimmt die Stelle zurück oder schickt einen Kommentar an die KI. Verglichen wird mit dem letzten Commit oder mit jedem anderen Commit und jeder Nachricht aus einer Zeitleiste, für alle Dateien zugleich. Hat die KI die Datei inzwischen geändert, wird nichts überschrieben, sondern gefragt. Im Menü: Übernehmen in den Ordner und Veröffentlichen |
| **Browser** | Der Browser der VM zum Zusehen und Bedienen |
| **Konsole** | Eine Shell in der VM |
| **Dienste** | Was in der VM weiterläuft: Laufzeit, Port und Ausgabe, starten und stoppen |
| **Leistung** | Was die VM verbraucht und erreicht |

Das Aussehen folgt Zed und Claude Code: flache Flächen, sehr feine Linien, wenig Kästen, kleine Schrift. Die Hauptfarbe für Knöpfe, Auswahl und Links ist das Grün der Blätter im Logo. Der Text im Chat hat 15 Pixel, alles darum herum 13 oder 11. Chat und Eingabefeld sind gleich breit und stehen in der Mitte. Was man selten braucht, erscheint erst unter der Maus; auf Geräten ohne Maus ist es immer da. Es gibt eine helle und eine dunkle Fassung, in den Einstellungen wählbar oder nach dem System. Ein Test prüft in beiden die Lesbarkeit der wichtigsten Farben.

Einstellungen sind eine eigene Ansicht mit den Tabs Allgemein, KIs, Werkzeuge, Gedächtnis und Zugang. Auf schmalen Bildschirmen wechseln sich Baum und Inhalt ab. Aus Test 2 übernehmen wir:

- Syntaxfarben im Browser nur bis zu einer Größengrenze, sonst hängt die Oberfläche.
- Schmal immer einspaltig, Kommentar durch Antippen der Zeile.
- Deutsch und Englisch von Anfang an, weitere Sprachen als zusätzliche Datei.
- Schriften und Symbole selbst ausliefern, auch die fetten Schnitte.

## 9. Code und Technik

```text
maisbot/
├── crates/
│   ├── protocol/   Nachrichten zwischen App, Hub, Runner und Brücke
│   ├── hub/        Server mit Datenbank und Verteilung (axum, SQLite)
│   ├── bridge/     Eigener Agent und Anbindung von Codex und Claude im Bereich "agents"
│   ├── runner/     Programm auf jedem Gerät
│   ├── vm/         Schnittstelle zu microsandbox
│   └── ui/         GPUI-Oberfläche für App und Browser
└── Dockerfile, compose.yaml
```

- Durchgehend Rust. `protocol` hängt von keinem anderen Teil ab und hat eine Versionsnummer, damit alte Runner sauber abgewiesen werden.
- **Bau im Container:** `docker compose up --build` übersetzt alles im Container und braucht nur Docker. Das Dockerfile gilt für x86-64 und ARM64.
- Versionen von microsandbox, Codex, Claude Code und GPUI Kit sind fest eingetragen. Aktualisiert wird bewusst und mit Tests.
- **Lizenz: GPL-3.0.** Damit dürfen wir Code aus Zed und OxideTerm übernehmen, mit Nennung der Herkunft. Den Quellcode offenlegen müssen wir erst, wenn wir Maisbot an andere weitergeben.

## 10. Meilensteine

Jeder Meilenstein endet mit etwas, das du selbst ausprobieren kannst. Die Reihenfolge holt die größten Risiken nach vorn.

| Nr. | Ergebnis | Fertig, wenn |
|---|---|---|
| **1. Durchstich** | Ein Container als Server, ein Runner, Eingabe noch über die Kommandozeile | Codex und Claude auf dem Server ändern Code in einer VM auf dem Gerät. Verzögerung je Aufruf ist gemessen. |
| **2. Verlauf und Neustart** | Datenbank, Ereignisse, Fortsetzen, Git-Stand nach jeder Antwort | Hub, Runner und VM werden mitten in der Arbeit beendet. Danach geht es ohne Verlust abgeschlossener Antworten weiter. |
| **3. Oberfläche** | Projekte, Sessions und Chat in App und Browser | Du beginnst in der App und machst im Browser weiter. |
| **4. Code und Feedback** | Dateien, Diff zwischen Ständen, Zeilenkommentare | Ein Kommentar führt zu einer neuen Änderung, die du sofort siehst. |
| **4b. Browser** | Browser je VM, Ansicht und Bedienung, Port-Vorschau | Die KI startet eine Webseite in der VM, prüft sie selbst, und du bedienst sie in der Oberfläche. |
| **5. Ordner** | Einlesen, Übernehmen, Konflikte, Rückgängig | Eigene Änderungen im Ordner gehen in keinem Testfall verloren. |
| **6. Alltag** | Grenzen, Warteschlange, Verbrauch, Fehlermeldungen, Sicherung, Autostart, Projektregeln | Du arbeitest eine Woche damit im lokalen Netz an einem echten Projekt. |
| **7. Schutz** | Passkey, Kopplung, Reverse Proxy, Netzregeln, Sitzungsschlüssel | Tests belegen: Ohne Anmeldung ist nur die Anmeldeseite erreichbar. Ein Agent liest keine Logins. Eine VM erreicht weder andere VMs noch ohne Freigabe das lokale Netz. |

Der Schutz kommt auf Wunsch zuletzt (entschieden am 28.12.2026). Bis Meilenstein 7 fertig ist, läuft Maisbot nur im lokalen Netz und mit einem einfachen Gerätecode als Übergangsschutz. Bis Meilenstein 6 nur mit Testprojekten.

**Stand Meilenstein 1 (2026-12-28):** Die ganze Kette läuft, auch mit dem fertigen Container. Offen: beide Logins im Container und die Verzögerung über ein echtes Netz. Anleitung: `README.md`.

- Beide KIs haben die Aufgabe aus Test 1 gelöst, die versteckten Tests bestehen 8 von 8. Rückfragen im selben Chat funktionieren.
- Ein kleinster Aufruf vom Hub in die VM und zurück dauert im Mittel 18 bis 20 ms, ohne echtes Netz dazwischen.
- Codex bekommt standardmäßig die verbundenen Apps des ChatGPT-Kontos. Maisbot schaltet sie, Plugins und Browser ab; die Websuche ist nur an, wenn der Nutzer sie erlaubt. Bei jedem Codex-Update die Werkzeugliste neu prüfen.
- Codex behält eine VM-Verbindung unter ihrer Kennung. Deshalb bekommt jede Runde eine neue Kennung.

**Stand Meilenstein 2 (2026-12-28):** Verlauf und Sessions liegen dauerhaft im Hub. Dateien gehen während der Arbeit etwa alle 2 Sekunden an den Hub, bei großen Projekten seltener.

- Eine Aufgabe läuft weiter, auch wenn der Client weg ist. Weitere Nachrichten an dieselbe Session warten, bis sie an der Reihe sind.
- Mit beiden KIs geprüft: Hub, Agenten, Runner und VM mitten in der Arbeit beendet, Aufgabe gestoppt. Abgeschlossene Antworten, Chat und Dateien blieben erhalten.
- Wird der Hub oder der Agentenbereich beendet, gilt die laufende Aufgabe als unterbrochen und wird nicht von selbst wiederholt. Wartende Nachrichten starten danach von selbst.
- Fällt nur der Runner oder die VM kurz aus, arbeitet die KI nach bis zu 60 Sekunden Wartezeit weiter. Der gerade laufende Befehl schlägt fehl.
- Nach jeder Aufgabe hält Maisbot den Stand in der VM fest. Nicht darin enthalten sind Dateien aus `.gitignore` und Git-Repos innerhalb des Projekts, Letztere werden im Verlauf genannt.
- Stände nach jeder Aufgabe bleiben, solange es die Session gibt. Die Zwischenstände der laufenden Synchronisierung räumt Git von selbst weg.

**Stand Meilenstein 5 (2026-12-28):** Projekte entstehen aus freigegebenen Ordnern, Änderungen gehen auf Klick zurück.

- Die Freigabe passiert nur auf dem Gerät selbst: `maisbot-runner allow <Ordner>`. Alles andere lehnt der Runner ab.
- Mit einem echten Ablauf geprüft, mit und ohne Git: eigene Änderung an anderer Stelle wird zusammengeführt, an derselben Stelle als Konflikt gezeigt, Rückgängig stellt den Ordner wieder her.
- Neue Sessions lesen den Ordner frisch ein.

**Stand Meilenstein 7 (2026-12-29):** Der Schutz ist gebaut und mit einem simulierten Passkey getestet, aber noch nicht unter einer echten HTTPS-Adresse.
- Anmeldung nur mit Passkey. Der erste entsteht mit dem Einmalcode aus dem Protokoll, weitere angemeldet oder mit einem Wiederherstellungscode.
- Runner, App und Kommandozeile zeigen einen Link, den du im Browser mit deinem Passkey bestätigst. Alternativ trägst du dort unter „Zugang“ den kurzen Code ein. Danach hat jedes Gerät seinen eigenen Schlüssel, der sich einzeln sperren lässt. Den gemeinsamen Gerätecode gibt es nicht mehr.
- Geräte zulassen, Passkeys ändern und neue Wiederherstellungscodes brauchen den Passkey erneut. Fehlversuche werden gebremst, Anmeldungen protokolliert.
- Der Schlüssel eines Runners öffnet nur die Verbindung des Runners, sonst nichts.
- `maisbot-runner autostart` startet den Runner mit der Anmeldung am Gerät.
- Nicht umgesetzt: Benutzer einladen und Projekte teilen. Datenbank und Prüfungen sind darauf vorbereitet.

**Stand Kommandozeile und App (2026-12-29):** Browser, App und Kommandozeile können dasselbe.

- `maisbot` läuft auf jedem Gerät, das den Hub erreicht. Es deckt Projekte, Sessions, Rückfragen, Konsole, Browser der VM, KIs, Werkzeuge, Zugang, Auslastung und Verbrauch ab. Ausnahme ist die Sprache.
- Heikle Aktionen aus App und Kommandozeile bestätigst du im Browser mit dem Passkey: Beide zeigen einen Link und einen Code zum Vergleichen. Die Bestätigung gilt fünf Minuten und nur für dieses Programm. Schlüssel von Agenten bekommen nie eine.
- Neue Passkeys entstehen weiterhin nur im Browser.

**Stand Meilenstein 6 (2026-12-28):** Grenzen, Warteschlange, Verbrauch, Projektregeln, Einstellungen, Löschen und Sicherung sind da. Es fehlt der Praxistest über eine Woche.

- Höchstens 8 KIs gleichzeitig (`MAISBOT_MAX_AGENTS`), weitere Aufgaben warten sichtbar. Sind alle VM-Plätze belegt, macht die am längsten ungenutzte VM Platz.
- Wechselt die KI in einer Session, bekommt die neue mit der nächsten Nachricht den Teil des Verlaufs, den sie verpasst hat, höchstens etwa 10.000 Tokens. Das gilt auch beim Zurückwechseln und nach einem verlorenen Chat.
- Beide KIs befolgen `CLAUDE.md` oder `AGENTS.md`. Maisbot liest die Datei zu Beginn jeder Aufgabe aus der Kopie im Hub.
- Je Projekt lässt sich das Internet sperren. Geprüft: Die KI arbeitet weiter, die VM erreicht nichts mehr. Alternativ sind nur bestimmte Seiten erlaubt, zum Beispiel `github.com *.npmjs.org`. Name und Adresse einer Verbindung müssen beide zu einer erlaubten Seite gehören. Zahlen-Adressen lassen sich nicht eintragen, damit das lokale Netz immer gesperrt bleibt.

## 11. Größte Risiken

| Risiko | Wann geklärt | Ausweg |
|---|---|---|
| Netzwerk zwischen Server und Gerät macht Agenten langsam | Meilenstein 1 | Aufrufe bündeln, notfalls Agenten auf dem Gerät ausführen |
| Ältere Server-CPU oder alter Kernel reichen für Claude Code oder Codex nicht | ohne AVX in Emulation bestanden, alter Kernel ungetestet | Mindestanforderungen nennen; der Bau startet beide zur Probe |
| Lücke in Maisbot ist aus dem Internet angreifbar | Meilenstein 7, dann laufend | Wenig Fläche vor der Anmeldung, Updates, notfalls Zugang wieder auf VPN beschränken |
| microsandbox ist noch Beta | laufend | Austausch hinter der Schnittstelle `vm` |
| Codex-Schnittstelle für VMs ist als experimentell markiert | bei jedem Update | Version festhalten, eigene Werkzeuge wie bei Claude |
| Lange Claude-Sessions sind mit ersetzten Werkzeugen schlechter | Meilenstein 6 | Claude in der VM ausführen, mit eigenem Schutz für den Login |
| Wasmtime 47 (in `exs` 0.3.0) beendet den Hub auf dem Mac, wenn ein Signal seinen Hilfsthread trifft, etwa am Ende von `git` | gelöst am 30.12.2026 | `exs` ab 0.3.1 mit Wasmtime 52, nicht zurückgehen |
| Handy im Browser funktioniert nicht gut genug | nach Meilenstein 3 | Handy zunächst nur zum Lesen, App später |

## 12. Entschieden und noch offen

**Entschieden am 28.12.2026:** ein einziger Container, offenes Internet in den VMs, öffentlicher Zugang über einen Reverse Proxy, Lizenz GPL-3.0. Dateien auf dem Hub und in der VM mit laufendem Abgleich, Bau im Container, keine Bindung an bestimmte Hardware.

**Noch offen:**

1. **Skalierung über einen Server hinaus:** Version 1 hat einen Hub mit SQLite, beliebig viele Geräte und einen Benutzer. Teilen zwischen Benutzern und der Abgleich zwischen Hubs sind vorbereitet, aber noch nicht im Einzelnen entworfen.

## 13. Werkzeuge: MCP und Plugins

**Stand 2026-12-29:** umgesetzt und mit beiden KIs geprüft.

- Der Hub ist die Mitte: Er spricht mit MCP-Servern, führt Plugins aus und bietet beides allen KIs an. Diese kennen weder Adressen noch Schlüssel.
- MCP-Server mit Befehl starten in der VM, nicht auf dem Server. Damit bleibt fremder Code dort, wo er hingehört.
- Vor Werkzeugen, die etwas ändern, fragt die KI im Chat: erlauben, hier immer erlauben, ablehnen. Ob ein Werkzeug nur liest, sagt sein Server selbst. Wer dem nicht traut, stellt „Immer fragen“ ein.
- Plugins sind ExS-Skripte in einer WebAssembly-Umgebung, mit Grenzen für Zeit, Speicher und erreichbare Adressen. Sie bieten Werkzeuge an, reagieren auf das Ende einer Aufgabe oder laufen regelmäßig.
- Maisbot ist selbst ein MCP-Server, für die eigenen KIs und mit einem eigenen Schlüssel für andere Programme.
- Verlangt ein MCP-Server eine Anmeldung statt eines Schlüssels, läuft sie im Browser des Nutzers (OAuth mit PKCE). Der Hub behält und erneuert den Zugang. Er gilt nur für die Adresse, für die er geholt wurde.
- Websuche ist eine feste Funktion, kein Plugin: Claude und Codex suchen bei ihrem Anbieter. Eigene Modelle haben keine Suche, deshalb sucht für sie Claude oder Codex in einer eigenen kleinen Aufgabe. Seiten liest der Server selbst und erreicht dabei nur öffentliche Adressen; Namen und Weiterleitungen werden geprüft.
- Jedes Werkzeug hat einen Schalter: Standard, davon abweichend das Projekt, davon abweichend die VM. Ist das Internet eines Projekts eingeschränkt, bleibt die Websuche dort aus.
- Offen: Anmeldung bei MCP-Servern, die eine vorher angelegte Kennung verlangen, Plugins mit eigener Oberfläche, eine Sammlung fertiger Plugins.

## 14. Sprache

Vorlesen und Diktieren kommen aus Exolynk (`lynk-voice`) und liegen als eigenes Paket in `crates/voice`. Gleich
geblieben sind Modelle, Stimme und Bedienung: Nichts startet von selbst, erkannter Text lässt sich vor dem Senden
ändern, und während des Diktats wird nicht vorgelesen. Anders als dort:

- **Browser und native App nutzen denselben Kern.** Im Browser rechnet ein Web Worker, in der App ein Thread. Die
  Erkennung läuft auf der Grafikeinheit, über WebGPU oder nativ.
- **Der Klang der Stimme entsteht im Kern** statt mit Bausteinen des Browsers, damit er überall gleich ist.
- **Die Modelle kommen vom Hub.** Er lädt sie beim ersten Gebrauch einmal, prüft die Prüfsummen und behält sie. Browser
  sprechen so weiter nur mit dem Hub, und die Quelle ist einstellbar.

## 15. Auslastung

Jeder Runner misst alle 5 Sekunden sein Gerät (`sysinfo`) und die laufenden VMs (Messwerte von microsandbox) und meldet
beides dem Hub. Der hält 10 Minuten im Speicher, nichts davon kommt in die Datenbank. Oberflächen fragen nur nach neuen
Messungen und nur, solange jemand sie sieht. Die Werte eines Geräts sieht nur sein Besitzer, die einer VM jeder, der
ihre Session sehen darf. Aus denselben Messungen weiß die Übersicht, welche VMs laufen; sie ist also höchstens einige Sekunden
alt. Kommt eine Messung zu spät, weil das Gerät viel zu tun hat, gilt etwa eine Minute lang die letzte.

## 16. KIs verwalten

**Stand 2026-12-29:** umgesetzt. Alles steht unter „Einstellungen, KIs“, die Konsole braucht es dafür nicht mehr.

- **Claude:** Die Bridge startet `claude auth login` unverändert. Maisbot zeigt die Ausgabe und reicht den Code weiter.
- **Codex:** Anmeldung über den `app-server`, mit Gerätecode oder API-Schlüssel.
- **Eigene KIs:** jeder Server mit OpenAI-Schnittstelle (`/v1/chat/completions`). Damit arbeitet der eigene Agent, siehe
  Abschnitt 17.
- **Kontextlänge:** Der Hub fragt den Modellserver vor jedem Auftrag, denn sie hängt von dessen Einstellung ab und nicht vom
  Modell. Ollama nennt sie erst, wenn das Modell geladen ist, darum lädt der Hub es vorher. llama.cpp, vLLM, LM Studio und
  OpenRouter haben eigene Felder. Der Wert in den Einstellungen ist nur noch eine Obergrenze. Sagt der Server nichts, gilt er
  allein, sonst 32.768. Unter 16.384 steht im Chat ein Hinweis.
- Der Schlüssel gehört zur Adresse: Ändert sie sich, muss er neu eingegeben werden.
- Je ein Konto für Claude und Codex; kein automatischer Wechsel zu einer anderen KI (entschieden am 31.12.2026).
- Nur der Besitzer des Servers verwaltet KIs. Anmeldungen, Adressen und Schlüssel verlangen den Passkey erneut.
- Offen: KIs je Nutzer, sobald es das Teilen gibt.

## 17. Eigener Agent und der Befehl `maisbot`

**Stand 2026-12-29:** umgesetzt und mit einem lokalen Modell (`qwen3-vl:8b` über Ollama) in einer VM geprüft.

- Der Agent läuft in der Bridge und braucht weder Claude Code noch Codex. Er kennt vier Werkzeuge: Befehl ausführen, Lesen,
  Schreiben, Ändern. Alles geschieht in der VM. `maisbot-bridge check` prüft ihn wie die beiden anderen.
- Er hält den Verlauf selbst und fasst ihn zusammen, wenn es eng wird (Abschnitt 31).
- Wiederholt ein Modell immer denselben Aufruf, bekommt es erst einen Hinweis, dann endet die Aufgabe.
- `maisbot` in der VM ist nur ein Bote. Der Hub startet dort je Aufgabe ein kleines Programm, das die Wünsche weiterreicht.
  Entschieden wird alles im Hub, die VM kennt keinen Schlüssel. Endet die Aufgabe, hört niemand mehr zu.
- Dauert ein Werkzeug länger als 20 Sekunden, etwa weil der Nutzer erst zustimmen muss, bekommt die KI eine Nummer und wartet
  mit `maisbot wait` weiter. So scheitert nichts an den Zeitgrenzen der Agenten.
- Chats ohne VM haben stattdessen zwei Werkzeuge: suchen und ausführen.

## 18. Bilder

**Stand 2026-12-29:** umgesetzt und mit `qwen3-vl:8b` geprüft.

- Der Nutzer wählt Bilder aus, fügt sie ein oder zieht sie auf das Eingabefeld. Die Oberfläche macht sie vorher kleiner
  (höchstens 1568 Pixel und 1,5 MB, als PNG oder JPEG) und dreht Fotos richtig herum. Der Hub prüft Art und Größe.
- Sie liegen in der Datenbank bei der Session und verschwinden mit ihr. Im Verlauf steht nur ihre Kennung; die Oberfläche
  holt ein Bild erst, wenn es zu sehen ist.
- Jede KI bekommt sie auf ihrem Weg. Wechselt der Nutzer die KI, kommen die letzten drei verpassten Bilder mit.
- Eigene Bilder, etwa Screenshots, sieht die KI mit dem Werkzeug Lesen.
- Kann ein Modell keine Bilder sehen, sagt Maisbot das im Chat, und die Aufgabe geht ohne sie weiter.

## 19. Dienste

**Stand 2026-12-29:** umgesetzt und in echten VMs geprüft.

- Ein Dienst ist ein Programm, das nach der Antwort der KI weiterläuft, meist ein Server. Der Nutzer startet ihn im Tab
  Dienste, jede KI mit `maisbot start_service`. Beide sehen dieselbe Liste, auch andere Server in der VM.
- In der VM kümmert sich `maisbot-service` darum. Es schreibt die Ausgabe mit (höchstens etwa 8 MB) und merkt sich, wie ein
  Dienst endete. Er hängt weder am Hub noch am Runner und überlebt deren Verbindungsabbruch.
- Der Hub merkt sich, welche Dienste laufen sollen. Startet die VM neu, starten sie mit; ist das Gerät wieder da, starten
  auch die VMs dafür. Was jemand gestoppt hat, bleibt aus.

## 20. Planer, Aufgaben und Chats

**Stand 2026-12-29:** umgesetzt, in echten VMs und mit einem lokalen Modell (qwen3-vl:8b) ausprobiert.

- Ein Klick auf das Projekt öffnet seine Seite mit den Tabs VMs, Aufgaben, Skills, Werkzeuge, Gedächtnis und Einstellungen. Der
  Planer ist nur ein Chat. Das Plus an einer VM legt einen Chat an; Aufgaben entstehen beim Planer oder im Tab Aufgaben.
- **Planer:** Jedes Projekt hat genau einen. Er arbeitet ohne VM, liest die Dateien aus dem Git-Speicher des Hubs,
  schreibt die Aufgabenliste und prüft Ergebnisse. Code schreibt er nicht. Er sieht nur sein Projekt.
- **Projekt, VM, Chats (2026-12-31):** Eine VM hat mehrere Chats mit denselben Dateien. Jeder beginnt für die KI von vorn, und jeder
  lässt sich später fortsetzen. In einer VM arbeitet immer nur ein Chat, weil sich zwei die Dateien gegenseitig ändern würden;
  Nachrichten in anderen Chats sind so lange geplant. Parallel geht es mit einer zweiten VM.
- **Aufgaben** haben Titel, Text und eine VM. Der Planer schlägt sie vor, der Nutzer kann sie ändern. Üblich ist die zuletzt benutzte,
  eine neue nur, wenn etwas klar getrennt ist. In derselben VM laufen sie nacheinander, in verschiedenen gleichzeitig, jede als
  eigener Chat. Starten kann sie nur der Nutzer, oder der Planer nach einer Rückfrage. Eigene Unteragenten braucht es nicht.
- Scheitert eine Aufgabe oder hält der Nutzer sie an, warten die folgenden derselben VM. Läuft nichts mehr, bekommt der Planer eine
  Nachricht und sieht nach, was entstanden ist. Hat der Nutzer angehalten oder nie mit ihm gesprochen, entfällt das.
- **Standard-Chats** gehören zu keinem Projekt. Sie finden über `find_tools` die Werkzeuge von Maisbot und können so in allen
  Projekten des Nutzers nachsehen, Chats starten und Aufgaben anlegen. Vor jeder Änderung fragt Maisbot.

## 21. Automatik

**Stand 2026-12-29:** umgesetzt, alle Auslöser in echten VMs geprüft.

- Eine Automatik besteht aus Auslöser, Auftrag und KI und gehört zu einem Projekt. Auslöser: Uhrzeit an gewählten Tagen
  (in der Zeitzone des Nutzers), alle paar Stunden, eine Aufgabe ist fertig, ein Dienst ist abgestürzt. Auslöser von außen
  (Webhooks, fremde GitHub-Issues) gibt es bewusst nicht.
- Alle Automatiken stehen auf einer Seite in der Seitenleiste, nach Projekten geordnet; das Projekt wählt man in der Automatik, auch nachträglich.
- Ein Lauf nach der Uhr bekommt eine neue VM mit den neuesten Dateien oder arbeitet immer in derselben VM, je nach Wahl. Dort ist
  jeder Lauf ein neuer Chat und wartet, solange eine andere KI arbeitet. Wird diese VM gelöscht, schaltet sich die Automatik aus. Nach einer Aufgabe oder einem Absturz arbeitet die KI in
  einem neuen Chat der betroffenen VM und bekommt das Ende seiner Ausgabe. Ist der letzte Lauf noch beschäftigt, fällt einer aus.
- War der Hub zur Uhrzeit aus, holt er den Lauf einmal nach.
- Der Hub sieht alle 20 Sekunden nach Diensten in laufenden VMs. Als Absturz zählt nur, was mindestens drei Sekunden lief
  und mit einem Fehler endete. Nach drei Abstürzen in einer Stunde schaltet sich die Automatik aus.

## 22. Suche, Archiv und Benachrichtigungen

**Stand 2026-12-29:** umgesetzt. Ob die Meldungen des Systems (Mac und Browser) wirklich erscheinen, ist noch nicht ausprobiert.

- **Suche:** SQLite führt einen Index über Nachrichten und Antworten (FTS5 mit Dreiergruppen, findet also auch Wortteile).
  Schritte und Ausgaben von Werkzeugen sind nicht dabei. Auch KIs mit den Werkzeugen von Maisbot können suchen.
- **Stoppen, Archivieren, Löschen:** Stoppen schaltet die VM nur aus. Archivieren sichert den Stand der Dateien im Hub und löscht die
  VM; Chats bleiben lesbar und durchsuchbar, und die nächste Nachricht holt alles in einer neuen VM zurück. Verloren gehen
  installierte Programme, Kompiliertes, Datenbanken, Logins im Browser und Dateien aus `.gitignore`; das steht vor der Bestätigung
  da. Löschen entfernt auch Chats und Dateien und warnt, wenn Änderungen nirgends übernommen sind.
- Aufgeräumt wird nie von selbst. Nach 30 Tagen ohne Nachricht schlägt die Oberfläche das Archivieren nur vor. Ausnahme: Läufe
  einer Automatik, die keine Dateien geändert haben, wandern beim nächsten Lauf ins Archiv.
- **Benachrichtigungen** macht die Oberfläche selbst, solange sie offen ist. Fertige Aufgaben eines Plans melden sich nicht
  einzeln, dafür spricht der Planer. Meldungen aufs Handy bei geschlossener Seite fehlen noch.

## 23. Veröffentlichen mit Git

**Stand 2026-12-29:** umgesetzt und mit einem Git-Server auf diesem Mac geprüft, auch mit dem lokalen Qwen. Mit GitHub selbst
und mit dem Passkey noch nicht ausprobiert.

- **Nur der Hub pusht.** Er hat die Dateien jeder VM ohnehin als Git-Objekte. Aus dem Stand macht er einen Commit im
  Namen des Nutzers. Commits der KI bleiben erhalten, die internen Zwischenstände von Maisbot gehen nie hinaus.
- **Der Zugang** (ein Schlüssel je Nutzer und Server) liegt in der Datenbank des Hubs und geht nur an diesen Server, nie über
  eine Weiterleitung, nie in eine VM oder zu einer KI. Ohne HTTPS sind nur Adressen im eigenen Netz erlaubt.
- **Vor jedem Push** zeigt Maisbot Adresse, Branch, Commits und Dateien. Gepusht wird genau dieser Commit. Für KIs gibt es
  `maisbot publish`; die Frage kommt jedes Mal, auch nach „Hier immer erlauben".
- **Nichts wird überschrieben:** kein `--force`. Liegen auf dem Branch fremde Commits oder fehlt die gemeinsame Historie,
  bricht Maisbot ab. Den Hauptbranch nimmt es nur, wenn ihn jemand ausdrücklich nennt oder das Repo noch leer ist.
- **Pull Requests** gehen mit GitHub, Gitea und Forgejo. Bei anderen Servern zeigt Maisbot den Link, den der Server nennt.
- Bei Projekten aus einem Ordner schlägt Maisbot die Adresse aus dessen Git-Einstellungen vor.
- Noch nicht dabei: ein Projekt direkt aus einer Git-Adresse, Holen neuer Commits vom Server, Git LFS und SSH-Schlüssel.

## 24. Skills

**Stand 2026-12-29:** umgesetzt.

- Skills liegen im Projekt unter `.agents/skills` oder `.claude/skills`, je Ordner eine `SKILL.md`. Gibt es einen Namen doppelt,
  gilt der aus `.agents`.
- Der Hub liest sie aus den gespeicherten Dateien und sagt jeder KI nur Name, Beschreibung und Pfad (höchstens 40 Skills mit je
  300 Zeichen). Den Rest liest sie selbst in der VM. Das kostet wenig Kontext und geht mit lokalen KIs genauso.
- Skripte eines Skills laufen nur in der VM, nie auf dem Server.
- Auch der Planer kennt sie und kann sie in Aufgaben nennen. Die Seite des Projekts zeigt sie im Reiter „Skills".

## 25. Bildschirm und Größe der VMs

**Stand 2026-12-29:** umgesetzt. Maisbot selbst ließ sich in einer großen VM bauen, starten und bedienen.

- **`screen`** zeigt der KI genau ein Programm mit Fenstern: starten, Bild speichern, klicken, tippen, ziehen, scrollen. Dahinter
  stehen Xvfb, Openbox und xdotool, ohne Desktop. Der Bildschirm läuft nur, wenn ihn jemand benutzt. Für Webseiten bleibt `browser`.
- Eine Grafikkarte gibt es nicht. Programme mit Vulkan zeichnet der Prozessor.
- Nach jedem Schritt speichert `screen` von selbst ein Bild und sagt, wo es liegt. Kleine Modelle raten sonst, statt hinzusehen.
- Der Bildschirm hat 1000 × 1000 Punkte, weil manche Modelle Orte in Tausendsteln des Bildes nennen statt in Pixeln.
- Ruft ein Modell `screen`, `browser` oder `maisbot` wie ein eigenes Werkzeug auf, führt der eigene Agent den Befehl trotzdem aus.
- Denkt ein lokales Modell sehr lange, ohne zu antworten oder etwas zu tun (je nach Kontext 6.000 bis 16.000 Token), bricht der
  eigene Agent ab und fordert eine Entscheidung. Nach zwei Versuchen endet die Aufgabe mit einer klaren Meldung.
- Die Pakete stecken in der neuen Grund-VM (etwa 250 MB mehr). VMs, die es schon gab, haben `screen` nicht und sagen das auch.
- **Größe (2026-12-31):** Prozessoren, Arbeitsspeicher und Platz stellt man mit Reglern ein, im Projekt als Vorgabe und in jeder VM
  einzeln. „Automatisch“ überlässt es dem Gerät: die Hälfte der Prozessoren (höchstens 4), ein Achtel des Speichers (höchstens
  8 GB) und 20 GB Platz. Mehr als das Gerät hat, bekommt keine VM. Ändern darf es nur, wem das Projekt gehört.
- Eine vorhandene VM wechselt Größe und Netz mit der nächsten Aufgabe oder dem nächsten Start, wenn nichts in ihr läuft, und behält
  ihre Dateien. Der Platz wird dabei nie wieder kleiner. microsandbox kann das Netz einer VM nicht ändern; deshalb übernimmt eine
  neue VM die ganze Platte der alten aus einem Schnappschuss (etwa 1,5 Sekunden). Was eine VM hat, steht in ihren Labels.
- Der Nutzer sieht den Bildschirm live und bedient ihn mit, siehe Abschnitt 27. Noch nicht dabei: Systempakete kann eine KI nicht nachinstallieren,
  weil sie in der VM kein Administrator ist.

## 26. Ein Satz Werkzeuge für alle KIs

**Stand 2026-12-30:** umgesetzt. `maisbot-bridge check` besteht mit allen Modellen von Codex, mit Claude Code und dem eigenen Agenten.
Mit einem echten Abo von Claude oder Codex ist es noch nicht ausprobiert.

- Die Brücke bietet einen einzigen MCP-Server an. Darin stehen `Bash`, `Read`, `Write` und `Edit` für die VM, die Websuche und
  alles, was der Hub aus MCP-Servern und Plugins freigibt. Der eigene Agent ruft dasselbe ohne Umweg auf.
- Damit gibt es auch nur einen Ort für Erlaubnisse: den Hub. Er fragt den Nutzer, egal welche KI etwas will.
- Alle KIs lesen denselben Hinweis zur VM. Verlauf, Änderungen und Ausgaben sehen bei allen gleich aus.
- Shell und Bildanzeige von Codex sind abgeschaltet. Nur `apply_patch` kommt mit dem Modell und lässt sich nicht abschalten; ohne
  eigenen Arbeitsort lehnt Codex jeden Aufruf ab. Die Prüfung stellt sicher, dass dabei keine Datei entsteht.
- `codex-exec-server` in der VM entfällt.
- Bei Anbietern bleiben ihre Websuche und ihre eigene Grundanweisung. Beides läuft nicht in Maisbot.

## 27. Ansichten bei Bedarf

**Stand 2026-12-30:** umgesetzt.

- Fest sind nur Chat und Dateien. Browser, Bildschirm und Dienste erscheinen, sobald dort etwas läuft. Alles andere
  holt das Plus hinter den Tabs, auch Konsole und Leistung.
- Das × nimmt nur den Tab weg, das Programm läuft weiter. Startet es neu, kommt der Tab wieder. Die Auswahl gilt, bis die
  Oberfläche neu geladen wird.
- **Bildschirm live:** `screen pipe` in der VM liest den Speicher von Xvfb und schickt nur bei Änderungen ein Bild, höchstens so
  schnell, wie das Gerät des Nutzers mitkommt. Maus, Tastatur und Kürzel wie Strg+S gehen zurück. Der Nutzer kann dort auch selbst
  ein Programm starten und beenden. Das Feld für den Befehl erscheint nur, solange keines läuft.
- **Mehrere Zuschauer:** Bildschirm und Browser können mehrere Geräte zugleich sehen und bedienen. Die Seite im Browser hat die
  Größe des Fensters, das sie zuletzt geöffnet oder geändert hat; die anderen zeigen sie eingepasst.
- **Mehrere Browser:** bis zu drei je VM, jeder mit eigenen Logins, zum Beispiel für zwei Nutzer eines Chats. Die KI erreicht sie
  mit `browser 2 …`.
- Was in der VM zu sehen ist, fragt die Oberfläche nur, während die KI arbeitet oder der Nutzer selbst in der VM ist.

## 28. Zurück, Rückfragen und Nachdenken

**Stand 2026-12-30:** umgesetzt und mit einem lokalen Modell (Qwen 3 VL 8B) in einer echten VM ausprobiert.

- **Zurück:** Unter jeder eigenen Nachricht führt ein Knopf hierher zurück, mit den Dateien oder nur im Chat. Die alte Nachricht
  steht dann zum Ändern im Feld. Gelöscht wird nichts: Einträge bekommen die Marke `gone`, der Stand der Dateien davor bleibt als
  Nummer in der Zeitleiste unter Dateien. Auch Branch und HEAD gehen zurück. Ignorierte Dateien und laufende Programme bleiben, wie sie sind.
- Die KIs beginnen danach einen neuen eigenen Chat und bekommen den gekürzten Verlauf vom Hub, alle auf demselben Weg.
- **Zurück mit Dateien** gilt für die ganze VM, nimmt also auch zurück, was ihre anderen Chats seither geändert haben.
- **Abzweigen:** eine neue VM mit dem Chat und den Dateien von dort. Verbrauch zählt dabei nicht doppelt.
- **Rückfragen, Plan, Schritte:** drei Werkzeuge für alle KIs: `ask_user`, `propose_plan` und `steps`. Eine Frage beendet die
  Antwort, und die nächste Nachricht beantwortet sie. So wartet nichts, belegt nichts und übersteht jeden Neustart. Der eigene
  Agent hält nach einer Frage von selbst an, weil kleine Modelle sonst weitermachen.
- **Erst planen:** Bis zum Knopf „Umsetzen“ lehnt die Brücke `Write` und `Edit` ab. Befehle sperrt sie nicht, die KI wird nur
  gebeten, damit nichts zu ändern.
- Eine Aufgabe des Planers mit offener Frage gilt weiter als laufend.
- **Nachdenken:** Kurz, Normal, Gründlich, Maximal. Claude bekommt `--effort`, Codex `effort`, eigene Server `reasoning_effort` und
  `enable_thinking`. Lehnt ein Server das ab, lässt der Agent es weg. Manche Modelle beachten es nicht.

## 29. Gedächtnis

**Stand 2026-12-30:** umgesetzt und mit einem lokalen Modell (Qwen 3 VL 8B) ausprobiert.

- Kurze Notizen, je höchstens 300 Zeichen: über ein Projekt (zusammen 4000 Zeichen) oder über den Benutzer (2000). Jede KI hört
  sie zu Beginn jeder Antwort vom Hub. Die Grenzen halten den Kontext lokaler Modelle klein.
- **Werkzeuge** für alle KIs: `remember` und `forget`. Die KI merkt sich Dinge selbst, der Chat zeigt es mit „Ändern“ und
  „Rückgängig“.
- **Vorher gefragt** wird, wenn die KI sagt, dass der Text aus einer Datei oder Seite stammt, und immer dann, wenn sie in der
  Session im Web war oder ein verbundenes Werkzeug benutzt hat. Sonst könnte eine fremde Seite spätere Sessions lenken. Bei
  Dateien hängt das an der Angabe der KI, das ist also kein sicherer Schutz.
- Notizen über den Benutzer kommen nicht in Projekte mit anderen Mitgliedern, denn die könnten sie sonst lesen.
- Zurückspringen im Chat ändert das Gedächtnis nicht.
- Zu sehen auf der Seite des Projekts und in den Einstellungen. Ausschalten lässt es sich wie ein Werkzeug: überall, für ein
  Projekt oder für eine VM.

## 30. Anhänge

**Stand 2026-12-30:** umgesetzt und mit einem lokalen Modell (Qwen 3 VL 8B) ausprobiert.

- Jede Datei bis 20 MB, 20 je Nachricht, über die Büroklammer, Einfügen oder Hineinziehen. Der Hub liest sie sofort: Text direkt,
  PDF, Word, Excel und PowerPoint mit **Xberg**. Was er nicht lesen kann, bleibt als Datei nutzbar, und das Feld sagt es.
- Xberg läuft in einem eigenen Prozess des Hubs, ohne dessen Variablen, 60 Sekunden lang, zwei zugleich. Eine kaputte oder böse
  Datei trifft so nicht den Hub. Eine echte Sandbox ist das nicht. Die Version ist fest, Texterkennung ist nicht dabei.
- **Jede KI** bekommt den Text vor der Frage, zusammen höchstens 16.000 Zeichen. Zahlen und Zeichen zählen dreifach, weil sie mehr
  Tokens brauchen. Von Tabellen kommt mit VM nur der Anfang, den Rest rechnet die KI dort mit einem Programm.
- `read_document` liest den Rest, sucht darin oder zeigt ein Bild. Es wird nur angeboten, wenn es noch mehr zu lesen gibt, weil
  kleine Modelle es sonst für schon Gezeigtes nehmen.
- **Scans** ohne Text: Die ersten 4 Bilder gehen mit. Der Hinweis darauf steht nach der Frage, sonst sieht Qwen sie nicht an. Das
  Modell muss Bilder verstehen.
- Die Originale liegen in der VM unter `/work/documents`, umgewandelter Text daneben als `NAME.txt`.
- Inhalte aus Anhängen gelten als fremd: `remember` fragt in so einer Session vorher.
- Nicht gesendete Anhänge vergisst der Hub nach einem Tag.

Verglichen wurde mit vier PDFs, einer Word- und einer Excel-Datei und einem Scan: Xberg 1.5.5 (Nachfolger von Kreuzberg, MIT, PDF in
reinem Rust) las alles und hielt Spalten auseinander. **anydoc** 0.2.5 lehnte ein PDF mit wenig Text ab und mischte Spalten, wäre
aber kleiner: ein Testprogramm hatte 11 statt 47 MB und 124 statt 363 Pakete.

## 31. Lange Chats zusammenfassen

**Stand 2026-12-30:** umgesetzt und mit einem lokalen Modell (Qwen 3 VL 8B) ausprobiert. Vorbild ist Pi, aber alle Grenzen sind
Anteile des Kontexts, weil Pis feste Zahlen nicht in kleine Modelle passen.

- Nur für eigene Modelle. Claude Code und Codex fassen ihre Chats selbst zusammen.
- Ab 3/4 des Kontexts kürzt der Agent erst alte Ausgaben. Reicht das nicht bis zur Hälfte, fasst er zusammen. Das neueste Viertel
  bleibt wörtlich, ebenso der laufende Auftrag. Aufrufe und ihre Ausgaben werden nie getrennt.
- Feste Gliederung: Ziel, Wünsche, Erledigt, Offen, Angaben, Nächstes. Die nächste Zusammenfassung schreibt die vorige fort. Die
  Liste der geänderten Dateien führt der Agent selbst, nicht das Modell.
- Was zu lang ist, liest das Modell in Teilen, nichts fällt vorher weg. Abgebrochene, leere und zu lange Antworten zählen nicht;
  nach vier Versuchen bleibt die alte Zusammenfassung mit dem Ende des Verlaufs, und der Chat sagt es.
- Zum Zusammenfassen soll das Modell nicht nachdenken. Modelle, die immer denken (wie `qwen3-vl:8b` bei Ollama), brauchen im Test
  eine halbe bis zwei Minuten. Dreht sich eines im Kreis, versucht es der Agent nur noch einmal.
- Meldet der Server „zu lang“, nimmt der Agent an, dass der Kontext nur halb so groß ist, und versucht es noch einmal.
- **Von Hand:** Neben dem Eingabefeld steht, wie voll der Chat der KI ist. Dort lässt er sich zusammenfassen, auf Wunsch mit dem
  Text im Feld als Hinweis. Das ist ein Auftrag ohne Antwort (`TurnRequest::summarize`), also gelten Warteschlange und Stopp.
- Solange es dauert, steht im Chat „Fasst den Chat zusammen …“ (`AgentEvent::SummingUp`, wird nicht gespeichert).
- **Im Chat** steht eine Trennlinie zum Aufklappen (`Entry::Summary`). Für Menschen bleibt der Chat vollständig.
- **Wechseln, Zurück, Abzweigen:** Was die KI verpasst hat und nicht hineinpasst, erzählt die letzte Zusammenfassung. Fehlt darin
  etwas, fasst ein eigenes Modell es vorher zusammen. Claude und Codex erfahren dann nur, wie viele Einträge fehlen.
