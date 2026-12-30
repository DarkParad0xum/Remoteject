//! Zusammenführen zweier Änderungen am selben Eintrag, Feld für Feld.
//!
//! `base` ist der Stand, den der Benutzer vor sich hatte, `mine` seine Änderung daran, `theirs`
//! was inzwischen gespeichert ist (anderer PC). Hat nur einer ein Feld geändert, gilt seine
//! Fassung. Haben es beide verschieden geändert, gewinnt keiner still: das Feld kommt zurück.

use crate::fault::Fault;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::i18n::{t, tf};

/// Führt `mine` und `theirs` zusammen; `Err`: Namen der Felder (JSON), die beide geändert haben.
/// `whole`: der Eintrag gilt als Ganzes (Anmeldedaten: Benutzer von dem einen und Kennwort von dem
/// anderen ergäben eine Anmeldung, die es nie gab).
pub fn values(base: &Value, mine: &Value, theirs: &Value, whole: bool) -> Result<Value, Vec<String>> {
    let mut clash = Vec::new();
    let out = merge(base, mine, theirs, whole, "", &mut clash);
    if clash.is_empty() {
        Ok(out)
    } else {
        Err(clash)
    }
}

fn merge(base: &Value, mine: &Value, theirs: &Value, whole: bool, name: &str, clash: &mut Vec<String>) -> Value {
    if mine == theirs || theirs == base {
        return mine.clone();
    }
    if mine == base {
        return theirs.clone();
    }
    let (Value::Object(b), Value::Object(m), Value::Object(t)) = (base, mine, theirs) else {
        clash.push(name.to_string());
        return mine.clone();
    };
    if whole {
        for (k, v) in m {
            if b.get(k) != Some(v) || t.get(k) != b.get(k) {
                clash.push(k.clone());
            }
        }
        if clash.is_empty() {
            clash.push(name.to_string());
        }
        return mine.clone();
    }
    let mut out = Map::new();
    let null = Value::Null;
    for k in m.keys().chain(t.keys().filter(|k| !m.contains_key(*k))) {
        let v = merge(b.get(k).unwrap_or(&null), m.get(k).unwrap_or(&null), t.get(k).unwrap_or(&null), false, if name.is_empty() { k } else { name }, clash);
        // Fehlt ein Feld auf der Seite, die gewinnt, fehlt es auch im Ergebnis
        if v != null || m.contains_key(k) && t.contains_key(k) {
            out.insert(k.clone(), v);
        }
    }
    clash.dedup();
    Value::Object(out)
}

/// Wie `values` für einen offenen Dialog: `base` ist der Stand beim Öffnen, `theirs` der jetzige. Haben
/// beide dasselbe geändert, bleibt der Dialog mit den Eingaben offen und `theirs` wird der neue
/// Ausgangspunkt: noch einmal speichern heißt dann bewusst überschreiben.
/// Der Bereich (`scope`) steht nicht im Inhalt, den setzt der Aufrufer.
pub fn typed<T: Serialize + DeserializeOwned + Clone>(base: &mut T, mine: &T, theirs: &T, whole: bool) -> Result<T, Fault> {
    let v = |x: &T| serde_json::to_value(x).map_err(|e| e.to_string());
    // Lässt sich das Ergebnis nicht lesen, haben beide auf verschiedene Arten umgestellt (zwei Varianten)
    let r = values(&v(base)?, &v(mine)?, &v(theirs)?, whole).and_then(|out| serde_json::from_value(out).map_err(|_| vec!["data".to_string()]));
    r.map_err(|f| {
        *base = theirs.clone();
        tf(
            "Der Eintrag wurde inzwischen an einem anderen PC geändert, an derselben Stelle ({}). Nichts wurde gespeichert, deine Eingaben stehen noch da. Noch einmal speichern überschreibt den anderen Stand, Abbrechen behält ihn.",
            "The entry was changed on another PC in the meantime, in the same place ({}). Nothing was saved, your input is still there. Saving again overwrites the other state, Cancel keeps it.",
            &[&labels(&f)],
        )
        .into()
    })
}

fn labels(fields: &[String]) -> String {
    let mut names: Vec<String> = Vec::new();
    for f in fields {
        let n = super::audit::field_label(f);
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names.join(", ")
}

/// Meldung, wenn zwei dasselbe verschieden geändert haben. `fields`: Namen aus `values`.
pub fn clash_text(fields: &[String]) -> String {
    tf(
        "Der Eintrag wurde inzwischen an einem anderen PC geändert, an derselben Stelle ({}). Nichts wurde gespeichert, der neue Stand ist geladen. Bitte die Änderung noch einmal machen.",
        "The entry was changed on another PC in the meantime, in the same place ({}). Nothing was saved, the new state is loaded. Please make the change again.",
        &[&labels(fields)],
    )
}

/// Meldung, wenn der Eintrag inzwischen gelöscht wurde.
pub fn gone_text() -> String {
    t(
        "Der Eintrag wurde inzwischen an einem anderen PC gelöscht. Nichts wurde gespeichert.",
        "The entry was deleted on another PC in the meantime. Nothing was saved.",
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn different_fields_merge_same_field_clashes() {
        let base = json!({"name": "Alt", "target": "a", "extra": {"x": 1, "y": 1}});
        let mine = json!({"name": "Neu", "target": "a", "extra": {"x": 2, "y": 1}});
        let theirs = json!({"name": "Alt", "target": "b", "extra": {"x": 1, "y": 3}});
        assert_eq!(values(&base, &mine, &theirs, false).unwrap(), json!({"name": "Neu", "target": "b", "extra": {"x": 2, "y": 3}}));
        let clash = json!({"name": "Anders", "target": "a", "extra": {"x": 1, "y": 1}});
        assert_eq!(values(&base, &mine, &clash, false).unwrap_err(), vec!["name"]);
        // Beide gleich geändert ist kein Streit
        assert_eq!(values(&base, &mine, &mine, false).unwrap(), mine);
        // Unverändert gespeichert: der andere Stand bleibt
        assert_eq!(values(&base, &base, &theirs, false).unwrap(), theirs);
    }

    #[test]
    fn credentials_count_as_a_whole() {
        let base = json!({"username": "a", "password": "1"});
        let mine = json!({"username": "b", "password": "1"});
        let theirs = json!({"username": "a", "password": "2"});
        assert!(values(&base, &mine, &theirs, true).is_err());
        assert_eq!(values(&base, &base, &theirs, true).unwrap(), theirs);
    }

    /// Wechselt der eine die Art (Schlüssel im JSON), während der andere darin etwas ändert
    #[test]
    fn switched_variant_clashes() {
        let base = json!({"data": {"Rdp": {"w": 1}}});
        let mine = json!({"data": {"Vnc": {"v": 1}}});
        let theirs = json!({"data": {"Rdp": {"w": 2}}});
        assert_eq!(values(&base, &mine, &theirs, false).unwrap_err(), vec!["data"]);
        let removed = json!({"data": {}});
        assert_eq!(values(&base, &removed, &base, false).unwrap(), removed);
    }
}
