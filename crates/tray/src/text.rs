//! The few words of the menu, in the language of the system.
use objc2_foundation::NSLocale;

const TEXTS: [(&str, &str, &str); 57] = [
    (
        "change_hint",
        "A new name or number of VMs restarts the runner; VMs go on running.",
        "Ein neuer Name oder eine neue Anzahl startet den Runner neu; VMs laufen weiter.",
    ),
    ("cpus", "Processors", "Prozessoren"),
    ("memory", "Memory", "Arbeitsspeicher"),
    ("disk", "Disk", "Festplatte"),
    ("default", "Default ({})", "Standard ({})"),
    ("default_only", "Default", "Standard"),
    ("defaults", "Default size of VMs", "Standardgröße der VMs"),
    (
        "defaults_hint",
        "Each VM can have another size, in its menu or in Maisbot. Changes count from the next start of a VM.",
        "Jede VM kann eine andere Größe haben, in ihrem Menü oder in Maisbot. Änderungen gelten ab dem nächsten Start einer VM.",
    ),
    ("open_web", "Open Maisbot in the browser", "Maisbot im Browser öffnen"),
    ("save", "Save", "Sichern"),
    ("save_restart", "Save and restart VM", "Sichern und VM neu starten"),
    ("size", "Size …", "Größe …"),
    (
        "size_hint",
        "Counts from the next start of the VM. A disk only grows.",
        "Gilt ab dem nächsten Start der VM. Die Festplatte kann nur wachsen.",
    ),
    ("autostart", "Start at login", "Beim Anmelden starten"),
    ("blocked", "Blocked by the server. Connect it again", "Vom Server gesperrt. Bitte neu verbinden"),
    ("busy", "one moment …", "einen Moment …"),
    ("cancel", "Cancel", "Abbrechen"),
    ("close", "Close", "Schließen"),
    ("connect", "Connect …", "Verbinden …"),
    ("connected", "Connected to {}", "Verbunden mit {}"),
    ("connecting", "Connecting to {} …", "Verbinde mit {} …"),
    ("connect_hint", "Your browser opens. Allow the device there.", "Dein Browser öffnet sich. Erlaube das Gerät dort."),
    ("copy", "Copy", "Kopieren"),
    ("cut", "Cut", "Ausschneiden"),
    ("delete", "Delete VM …", "VM löschen …"),
    ("delete_do", "Delete", "Löschen"),
    (
        "delete_hint",
        "Chats and files stay in Maisbot, in the archive. Files that .gitignore excludes and installed programs are lost. A new message brings the VM back.",
        "Chats und Dateien bleiben in Maisbot, im Archiv. Dateien, die .gitignore ausschließt, und installierte Programme gehen verloren. Eine neue Nachricht bringt die VM zurück.",
    ),
    ("delete_sure", "Delete the VM “{}”?", "VM „{}“ löschen?"),
    ("edit", "Edit", "Bearbeiten"),
    ("failed", "That did not work", "Das hat nicht geklappt"),
    ("fixed", "Set by the variable {}", "Durch die Variable {} festgelegt"),
    (
        "full",
        "All places for VMs are taken. Stop another VM first.",
        "Alle Plätze für VMs sind belegt. Stoppe zuerst eine andere VM.",
    ),
    ("hub", "Maisbot server", "Maisbot-Server"),
    ("log", "Show log", "Protokoll zeigen"),
    ("max_vms", "VMs at the same time", "VMs gleichzeitig"),
    ("more", "More VMs", "Weitere VMs"),
    ("name", "Name of the device", "Name des Geräts"),
    ("new", "Not connected yet", "Noch nicht verbunden"),
    ("no_vms", "No VMs on this device", "Keine VMs auf diesem Gerät"),
    ("offline", "No connection to {}", "Keine Verbindung zu {}"),
    ("ok", "OK", "OK"),
    ("open", "Open Maisbot", "Maisbot öffnen"),
    ("paste", "Paste", "Einsetzen"),
    ("quit", "Quit runner", "Runner beenden"),
    ("quit_do", "Quit", "Beenden"),
    ("quit_hint", "All running VMs stop. Their files stay.", "Alle laufenden VMs stoppen. Ihre Dateien bleiben."),
    ("quit_sure", "Quit the runner?", "Runner beenden?"),
    ("restart", "Restart", "Neu starten"),
    ("restart_runner", "Restart runner", "Runner neu starten"),
    ("select_all", "Select all", "Alles auswählen"),
    ("settings", "Settings …", "Einstellungen …"),
    ("start", "Start", "Starten"),
    ("stop", "Stop", "Stoppen"),
    ("title", "Maisbot Runner", "Maisbot Runner"),
    ("vms", "{} of {} VMs running", "{} von {} VMs laufen"),
    ("work_hint", "The AI that works there is interrupted.", "Die KI, die dort arbeitet, wird unterbrochen."),
    ("work_sure", "An AI is still working", "Eine KI arbeitet noch"),
];

fn german() -> bool {
    NSLocale::preferredLanguages().firstObject().is_some_and(|first| first.to_string().starts_with("de"))
}

fn find(key: &str, german: bool) -> &'static str {
    let found = TEXTS.iter().find(|(known, ..)| *known == key);
    found.map_or("?", |(_, en, de)| if german { de } else { en })
}

pub fn text(key: &str) -> &'static str {
    find(key, german())
}

/// Puts the values in the places that are marked with `{}`.
pub fn fill(key: &str, values: &[&str]) -> String {
    values.iter().fold(text(key).to_owned(), |text, value| text.replacen("{}", value, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_has_all_its_words() {
        let code = include_str!("mac.rs");
        for call in ["text(\"", "fill(\"", "choice(\""] {
            for key in code.split(call).skip(1).filter_map(|rest| rest.split('"').next()) {
                assert!(find(key, false) != "?" && find(key, true) != "?", "{key}");
            }
        }
        for (key, en, de) in TEXTS {
            assert_eq!(en.matches("{}").count(), de.matches("{}").count(), "{key}");
        }
    }
}
