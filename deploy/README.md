# robos auf der Synology

Bis Meilenstein 7 (Schutz) nur im Heimnetz, bis Meilenstein 6 nur mit Testprojekten: Die Verbindung ist noch unverschlüsselt.

## Container

1. Auf dem Mac `deploy/build.sh` ausführen (braucht `brew install zig cargo-zigbuild`). Das Ergebnis ist `dist/robos.tar.gz`.
2. Die Datei in File Station in den Ordner `docker` hochladen und dort entpacken. Es entsteht `docker/robos`.
3. Container Manager, Projekt, Erstellen: Name `robos`, Pfad `docker/robos`, vorhandene `compose.yaml` verwenden.
4. Der Bau lädt Claude Code und Codex herunter und startet beide einmal zur Probe. Bricht er dort ab, laufen sie auf diesem Gerät nicht.
5. Im Protokoll des Containers steht einmalig der Gerätecode (`new device code`). Er liegt auch in `data/hub/device-code`.

## Anmelden

Im Container Manager beim Container `robos` ein Terminal mit `bash` öffnen:

    robos-login claude
    robos-login codex

## Runner auf dem Mac

    ROBOS_HUB_URL=ws://ADRESSE-DER-SYNOLOGY:8470/runner ROBOS_TOKEN=GERÄTECODE cargo run --release -p robos-runner

## Sichern

Alles Wichtige liegt im Ordner `data`. Vor dem Kopieren den Container anhalten. `data/agents` enthält die Logins, also nicht weitergeben.

## Bedienen

    export ROBOS_HUB=http://ADRESSE-DER-SYNOLOGY:8470 ROBOS_TOKEN=GERÄTECODE
    cargo run --release -p robos -- status
    cargo run --release -p robos -- latency test1

`robos` ohne Angaben zeigt alle Befehle.
