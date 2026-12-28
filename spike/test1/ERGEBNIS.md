# Test 1: Agent außerhalb, Ausführung in der VM

Stand: 28.12.2026, Mac mit Apple Silicon und 32 GB RAM. Wegwerf-Code, nicht für Version 1 gedacht.

**Ergebnis: bestanden.** Codex und Claude Code können auf dem Server laufen und nur in der VM arbeiten.

## Aufbau

- microsandbox 0.8.7, Codex CLI 0.180.0 (`gpt-6-luna`, Voreinstellung), Claude Code 2.1.352 (`claude-opus-5-5`)
- VMs ohne Internet, Agenten auf dem Mac, Login per Abo
- Codex: `codex app-server` außen, `codex exec-server` in der VM, verbunden über `msb exec --stream`
- Claude: eigene Werkzeuge aus (`--tools ""`), dafür vier MCP-Werkzeuge aus `vm_tools.py`
- Vergleich: Claude mit eigenen Werkzeugen direkt auf dem Mac

## Ergebnisse

| Lauf | Runde 1, kleines Projekt | Runde 2, Dateien bis 2.650 Zeilen |
|---|---|---|
| Claude, Werkzeuge in der VM | 8/8 | 11/11, 11/11, 11/11 |
| Claude normal | 8/8 | 11/11, 11/11, 11/11 |
| Codex, Ausführung in der VM | 8/8 | 10/11, 10/11 |

Gezählt sind Tests, die die Agenten nicht kannten. Codex verfehlte zweimal denselben Randfall (mehrere Leerzeilen, eine davon mit Leerzeichen). Das ist ein Fehler im geschriebenen Code, nicht in der Verbindung zur VM.

| Messwert | Wert |
|---|---|
| Claude in Runde 2, VM | 45 bis 67 s |
| Claude in Runde 2, normal | 52 bis 64 s |
| Werkzeugaufruf in die VM | Median 89 ms, höchstens 260 ms, 41 Aufrufe ohne Fehler |
| VM aus Snapshot starten | etwa 0,4 s |
| RAM pro Claude-Prozess | etwa 156 MB (eine Messung nach 20 s) |
| RAM Codex-Server mit zwei Sessions | etwa 164 MB |

Zwei Codex-Sessions liefen gleichzeitig über einen Server und einen Login, jede in ihrer eigenen VM.

## Grenzen

- Kleine Stichprobe, nur Python, keine langen Sessions.
- Für Codex gibt es keinen Vergleichslauf ohne VM.
- Der Agent lief auf demselben Mac wie die VM. Mit der Synology kommt die Netzwerkzeit dazu.
- Kein gezielter Ausbruchsversuch. Geprüft ist nur: kein Internet, keine Mac-Ordner sichtbar, alle Änderungen in der VM.
- Hooks, Skills, `CLAUDE.md` und MCP-Server aus dem Repo sind nicht getestet.
- Linux und Windows sind nicht getestet.

## Für Version 1 gelernt

- Codex über den App Server anbinden, nicht über `codex exec`: Nur dort lassen sich VM und Ordner pro Chat festlegen.
- `include_local = false` setzen, sonst könnte Codex auch auf dem Server selbst ausführen.
- Dateien über die Standardeingabe in die VM schreiben. Als Argument scheitern große Dateien.
