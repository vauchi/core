// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Drive the app through actions and inputs from its current presentation.

use vauchi_app::ui::{
    ActionListItem, ActionResult, AppEngine, AppScreen, Component, PreparedSurface, ScreenModel,
    ToggleItem, UserAction, WorkflowEngine,
};
use vauchi_core::api::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField};
use vauchi_core::exchange::capability::{DeviceCapabilities, Platform};
use vauchi_core::{ActionSpec, Command, Event, ImportSource, PresentationNode, SurfaceId};
use vauchi_core_testkit::scenarios::presentation;

fn contextual_action(
    commands: &[Command],
    label: &str,
) -> Option<(SurfaceId, vauchi_core::InteractionId)> {
    commands.iter().find_map(|command| match command {
        Command::SetContextBar {
            surface_id, bar, ..
        } => [&bar.back, &bar.navigation, &bar.primary, &bar.secondary]
            .into_iter()
            .filter_map(|action| action.as_ref())
            .find(|action| action.label == label)
            .map(|action| (surface_id.clone(), action.interaction_id.clone())),
        Command::PresentOverlay {
            surface_id,
            overlay,
            ..
        } => overlay
            .items
            .iter()
            .find(|action| action.label == label)
            .map(|action| (surface_id.clone(), action.interaction_id.clone())),
        _ => None,
    })
}

fn secondary_launcher(commands: &[Command]) -> Option<(SurfaceId, ActionSpec)> {
    commands.iter().find_map(|command| match command {
        Command::SetContextBar {
            surface_id, bar, ..
        } => bar
            .secondary
            .clone()
            .map(|action| (surface_id.clone(), action)),
        _ => None,
    })
}

pub fn dispatch_contextual_action(engine: &mut AppEngine, label: &str) -> bool {
    let initial = engine
        .initial_commands()
        .expect("compose current presentation");
    if let Some((surface_id, interaction_id)) = contextual_action(&initial, label) {
        engine
            .dispatch(Event::ActionActivated {
                surface_id,
                interaction_id,
            })
            .expect("dispatch contextual action");
        return true;
    }

    let Some((surface_id, launcher)) = secondary_launcher(&initial) else {
        return false;
    };
    let overlay = engine
        .dispatch(Event::ActionActivated {
            surface_id,
            interaction_id: launcher.interaction_id,
        })
        .expect("open secondary-action overlay");
    let Some((surface_id, interaction_id)) = contextual_action(&overlay, label) else {
        return false;
    };
    engine
        .dispatch(Event::ActionActivated {
            surface_id,
            interaction_id,
        })
        .expect("dispatch secondary contextual action");
    true
}

pub fn rename_group(engine: &mut AppEngine, group_id: &str, new_name: &str) {
    engine.navigate_to(AppScreen::GroupDetail {
        group_id: group_id.to_owned(),
    });
    assert!(
        dispatch_contextual_action(engine, "Rename"),
        "open the rename form"
    );
    let form = engine.initial_commands().expect("group rename form");
    engine
        .dispatch(presentation::enter_text(
            &form,
            "Group Name",
            new_name.to_owned(),
        ))
        .unwrap();
    assert!(
        dispatch_contextual_action(engine, "Rename"),
        "submit the new name"
    );
}

/// Opens the add-entry form from My Info, picks a phone number and types
/// `value`. Stops before save.
pub fn start_adding_phone(engine: &mut AppEngine, value: &str) {
    engine.navigate_to(AppScreen::MyInfo);
    for action in [
        UserAction::ActionPressed {
            action_id: "add_field".into(),
        },
        UserAction::ListItemSelected {
            component_id: "entry_types".into(),
            item_id: "phone".into(),
        },
        UserAction::TextChanged {
            component_id: "field_value".into(),
            value: value.into(),
        },
    ] {
        let _ = engine.handle_action(action);
    }
    let form = serde_json::to_string(&engine.current_screen()).expect("screen serializes");
    assert!(
        form.contains(value),
        "the add-entry form does not hold {value}"
    );
}

/// Ticks each group in the open add-entry form, and checks the form shows
/// it ticked.
pub fn share_new_entry_with(engine: &mut AppEngine, group_ids: &[String]) {
    for group_id in group_ids {
        let _ = engine.handle_action(UserAction::ItemToggled {
            component_id: "group_visibility".into(),
            item_id: group_id.clone(),
        });
        let ticked = engine.current_screen().components.iter().any(|c| {
            matches!(c, Component::ToggleList { id, items, .. }
                if id == "group_visibility"
                    && items.iter().any(|item| &item.id == group_id && item.selected))
        });
        assert!(ticked, "the form does not show group {group_id} ticked");
    }
}

pub fn own_card_values(engine: &AppEngine) -> Vec<String> {
    engine
        .vauchi()
        .own_card()
        .expect("own card loads")
        .expect("identity exists")
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect()
}

/// Save in the add-entry form was answered with the alert that `missed` of
/// the picked groups did not get the new entry, not with a return to My Info.
pub fn assert_told_groups_missed(result: &ActionResult, missed: usize) {
    let ActionResult::ShowAlert { title, message } = result else {
        panic!("a grant that did not land must be reported, got {result:?}");
    };
    assert_eq!(title, "Saved, but not shared");
    assert_eq!(
        message,
        &format!(
            "Your new detail was saved, but {missed} of the groups you picked did \
             not get it. Open the group to share it."
        )
    );
}

pub fn save_form(engine: &mut AppEngine) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: "submit".into(),
    })
}

pub fn screen_texts(screen: &ScreenModel) -> Vec<String> {
    screen
        .components
        .iter()
        .filter_map(|c| match c {
            Component::Text { content, .. } => Some(content.clone()),
            Component::Banner { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn toggle_list(screen: &ScreenModel, list: &str) -> Vec<ToggleItem> {
    screen
        .components
        .iter()
        .filter_map(|c| match c {
            Component::ToggleList { id, items, .. } if id == list => Some(items.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// (label, detail) for each row of an action list.
pub fn action_rows(screen: &ScreenModel, list: &str) -> Vec<(String, Option<String>)> {
    action_items(screen, list)
        .into_iter()
        .map(|item| (item.label, item.detail))
        .collect()
}

pub fn action_items(screen: &ScreenModel, list: &str) -> Vec<ActionListItem> {
    screen
        .components
        .iter()
        .filter_map(|c| match c {
            Component::ActionList { id, items } if id == list => Some(items),
            _ => None,
        })
        .flatten()
        .cloned()
        .collect()
}

// ── Groups list and a group's own entries ──────────────────────

pub fn open_groups(engine: &mut AppEngine) -> ScreenModel {
    engine.navigate_to(AppScreen::Groups)
}

/// Opens the group and switches the entry on for it there.
pub fn show_entry_from_group_screen(engine: &mut AppEngine, group_id: &str, field_id: &str) {
    engine.navigate_to(AppScreen::GroupDetail {
        group_id: group_id.to_owned(),
    });
    let offered = toggle_list(&engine.current_screen(), "field_visibility");
    assert!(
        offered
            .iter()
            .any(|item| item.id == field_id && !item.selected),
        "the group screen offers no switched-off toggle for the entry: {offered:?}"
    );
    let _ = engine.handle_action(UserAction::ItemToggled {
        component_id: "field_visibility".into(),
        item_id: field_id.to_owned(),
    });
    assert!(
        engine
            .vauchi()
            .get_group(group_id)
            .expect("group loads")
            .is_field_visible(field_id),
        "the switch did not share the entry with the group"
    );
}

// ── An entry and who sees it ───────────────────────────────────

pub fn open_entry(engine: &mut AppEngine, field_id: &str) -> ScreenModel {
    engine.navigate_to(AppScreen::MyInfoEntryDetail {
        field_id: field_id.to_string(),
    })
}

/// (group, switched on) for each group the entry screen lists.
pub fn entry_group_switches(screen: &ScreenModel) -> Vec<(String, bool)> {
    toggle_list(screen, "group_visibility")
        .into_iter()
        .map(|item| (item.label, item.selected))
        .collect()
}

/// The entry screen lists each contact Core sends the entry to exactly
/// once and no one else, each with a reason that is true for that contact:
/// a group of theirs that shows the entry, a grant for them alone, or the
/// card's setting for all, which no longer reaches anyone once a group
/// shows the entry.
pub fn assert_viewers_are_who_core_sends_to(
    engine: &AppEngine,
    screen: &ScreenModel,
    field_id: &str,
) {
    let vauchi = engine.vauchi();
    // A field any group shows is closed to the card's setting for all.
    let shown_to_all = vauchi
        .own_card()
        .expect("own card loads")
        .is_some_and(|card| card.is_field_shown(field_id))
        && !vauchi
            .list_groups()
            .expect("groups load")
            .iter()
            .any(|g| g.is_field_visible(field_id));
    let mut expected = std::collections::BTreeMap::new();
    for contact in vauchi.list_contacts().expect("contacts load") {
        let id = contact.id();
        if !vauchi
            .get_effective_field_visibility(id, field_id)
            .expect("effective visibility")
        {
            continue;
        }
        let groups = vauchi.get_groups_for_contact(id).expect("groups load");
        let mut reasons: Vec<Option<String>> = groups
            .iter()
            .filter(|g| g.is_field_visible(field_id))
            .map(|g| Some(format!("via {}", g.name())))
            .collect();
        let alone = vauchi
            .get_contact_visibility_overrides(id)
            .expect("overrides load")
            .get(field_id)
            == Some(&true);
        if alone {
            reasons.push(None);
        }
        if shown_to_all {
            reasons.push(Some("All contacts".to_string()));
        }
        expected.insert(
            id.to_string(),
            (contact.display_name().to_string(), reasons),
        );
    }
    let rows = action_items(screen, "visible_contacts");
    let mut listed: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    listed.sort_unstable();
    let names = |ids: &[&str]| -> Vec<String> {
        ids.iter()
            .map(|id| {
                expected
                    .get(*id)
                    .map_or(id.to_string(), |(name, _)| name.clone())
            })
            .collect()
    };
    let sent: Vec<&str> = expected.keys().map(String::as_str).collect();
    assert_eq!(
        listed,
        sent,
        "the screen lists {:?}, Core sends to {:?}",
        names(&listed),
        names(&sent)
    );
    for row in &rows {
        let (name, reasons) = &expected[&row.id];
        assert_eq!(
            &row.label, name,
            "the row for {name} is labelled {:?}",
            row.label
        );
        assert!(
            reasons.contains(&row.detail),
            "{name}'s reason {:?} is not one of {reasons:?}",
            row.detail
        );
    }
}

/// The entry screen states how many contacts see the entry.
pub fn assert_viewer_count_stated(screen: &ScreenModel) {
    let count = action_rows(screen, "visible_contacts").len();
    let wanted = if count == 0 {
        "No contacts can see this entry.".to_string()
    } else {
        format!("Visible to {count} contacts")
    };
    let texts = screen_texts(screen);
    assert!(texts.contains(&wanted), "{wanted:?} is not among {texts:?}");
}

// ── A contact's visibility screen ──────────────────────────────

/// The real route: contact detail, then its visibility screen.
pub fn open_contact_visibility(engine: &mut AppEngine, contact_id: &str) {
    let _ = engine.navigate_to(AppScreen::ContactDetail {
        contact_id: contact_id.to_string(),
    });
    let _ = engine.navigate_to(AppScreen::ContactVisibility {
        contact_id: contact_id.to_string(),
    });
}

pub fn entry_switches(engine: &AppEngine) -> Vec<ToggleItem> {
    let items = toggle_list(&engine.current_screen(), "field_toggles");
    assert!(!items.is_empty(), "the screen has no entry switches");
    items
}

/// Each switch is on exactly when Core sends the entry to the contact.
pub fn assert_switches_follow_core(engine: &AppEngine, contact_id: &str) {
    for item in entry_switches(engine) {
        let sent = engine
            .vauchi()
            .get_effective_field_visibility(contact_id, &item.id)
            .expect("effective visibility");
        assert_eq!(item.selected, sent, "entry {}", item.id);
    }
}

/// An entry set for the contact says so; any other entry names a group of
/// theirs when one grants it, and never claims a setting for them.
pub fn assert_reasons_tell_groups_from_overrides(engine: &AppEngine, contact_id: &str, name: &str) {
    let vauchi = engine.vauchi();
    let overrides = vauchi
        .get_contact_visibility_overrides(contact_id)
        .expect("overrides load");
    assert!(!overrides.is_empty(), "{name} has no overrides");
    let groups = vauchi
        .get_groups_for_contact(contact_id)
        .expect("groups load");
    for item in entry_switches(engine) {
        let reason = item.subtitle.clone().unwrap_or_default();
        match overrides.get(&item.id) {
            Some(true) => assert_eq!(reason, format!("Set for {name}: visible")),
            Some(false) => assert_eq!(reason, format!("Set for {name}: hidden")),
            None => {
                assert!(
                    !reason.starts_with("Set for"),
                    "entry {} claims a setting for {name}: {reason}",
                    item.id
                );
                if let Some(group) = groups.iter().find(|g| g.is_field_visible(&item.id)) {
                    assert_eq!(reason, format!("Visible via {}", group.name()));
                }
            }
        }
    }
}

/// Flips the entry's switch, saves, and checks Core now sends the opposite;
/// leaves the contact's visibility screen open again.
pub fn flip_entry_switch(engine: &mut AppEngine, contact_id: &str, field_id: &str) {
    let sent = |engine: &AppEngine| {
        engine
            .vauchi()
            .get_effective_field_visibility(contact_id, field_id)
            .expect("effective visibility")
    };
    let before = sent(engine);
    for action in [
        UserAction::ItemToggled {
            component_id: "field_toggles".into(),
            item_id: field_id.to_owned(),
        },
        UserAction::ActionPressed {
            action_id: "save".into(),
        },
    ] {
        let _ = engine.handle_action(action);
    }
    assert_eq!(
        sent(engine),
        !before,
        "the switch for {field_id} changed nothing"
    );
    let _ = engine.navigate_to(AppScreen::ContactVisibility {
        contact_id: contact_id.to_string(),
    });
}

// ── The contact list ────────────────────────────────────────────

/// (name, the line under it) of each row the contact list shows.
pub fn contact_list_rows(screen: &ScreenModel) -> Vec<(String, Option<String>)> {
    screen
        .components
        .iter()
        .filter_map(|c| match c {
            Component::List { id, items, .. } if id == "contacts" => Some(items),
            _ => None,
        })
        .flatten()
        .map(|item| (item.name.clone(), item.subtitle.clone()))
        .collect()
}

fn re_rendered_rows(result: ActionResult) -> Vec<(String, Option<String>)> {
    let ActionResult::UpdateScreen(screen) = result else {
        panic!("the contact list did not re-render, got {result:?}");
    };
    contact_list_rows(&screen)
}

/// Types `query` into the contact list's search; returns the rows it shows.
pub fn search_contact_list(engine: &mut AppEngine, query: &str) -> Vec<(String, Option<String>)> {
    engine.navigate_to(AppScreen::Contacts);
    re_rendered_rows(engine.handle_action(UserAction::SearchChanged {
        component_id: "contact_search".into(),
        query: query.into(),
    }))
}

/// Taps the group's filter on the contact list; returns the rows it shows.
pub fn filter_contact_list(
    engine: &mut AppEngine,
    group_id: &str,
) -> Vec<(String, Option<String>)> {
    engine.navigate_to(AppScreen::Contacts);
    re_rendered_rows(engine.handle_action(UserAction::ActionPressed {
        action_id: format!("filter_group:{group_id}"),
    }))
}

/// Opens the contact from the list and taps Delete Contact under its
/// actions: the app asks to confirm before it deletes anything.
pub fn ask_to_delete_contact(engine: &mut AppEngine, name: &str) {
    engine.navigate_to(AppScreen::Contacts);
    let list = engine.initial_commands().expect("compose the contact list");
    let detail = engine
        .dispatch(presentation::select_row(&list, name))
        .expect("open the contact");
    let mut tap = |commands: &[Command], label: &str| {
        // The surface opened last answers taps; an earlier one is inactive.
        let (surface_id, interaction_id) = commands
            .iter()
            .rev()
            .find_map(|command| contextual_action(std::slice::from_ref(command), label))
            .unwrap_or_else(|| panic!("{name}'s detail offers no {label:?}"));
        engine
            .dispatch(Event::ActionActivated {
                surface_id,
                interaction_id,
            })
            .unwrap_or_else(|e| panic!("tap {label:?}: {e:?}"))
    };
    let menu = tap(&detail, "Actions");
    let asked = tap(&menu, "Delete Contact");
    assert!(
        presentation::on_surface(&asked, |node| {
            matches!(node, vauchi_core::PresentationNode::Confirmation { .. }).then_some(())
        })
        .is_some(),
        "deleting {name} was not confirmed first"
    );
}

/// Every string the screen carries, in whatever component.
pub fn screen_strings(screen: &ScreenModel) -> Vec<String> {
    fn strings(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) => out.push(text.clone()),
            serde_json::Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
            serde_json::Value::Object(map) => map.values().for_each(|item| strings(item, out)),
            _ => {}
        }
    }
    let screen = serde_json::to_value(screen).expect("ScreenModel serializes");
    let mut texts = Vec::new();
    strings(&screen, &mut texts);
    texts
}

/// Opens the contact from the list; returns every string its detail carries.
pub fn contact_detail_texts(engine: &mut AppEngine, name: &str) -> Vec<String> {
    engine.navigate_to(AppScreen::Contacts);
    let list = engine.initial_commands().expect("compose the contact list");
    engine
        .dispatch(presentation::select_row(&list, name))
        .expect("open the contact");
    screen_strings(&engine.current_screen())
}

/// A link the app asks the shell to open, with the label of the action
/// that opens it.
pub type Opening = (String, String);

/// What a field of Bob's opens on `platform`, the way a shell drives it:
/// the contact screen is projected, each of the field row's actions is
/// reduced and dispatched, and the link the engine asks for is read. The
/// first is the row's own tap, `None` when the row is not tappable; then
/// every extra choice the row offers.
pub fn field_openings(platform: Platform, field: ContactField) -> (Option<Opening>, Vec<Opening>) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let field_id = field.id().to_string();
    let mut card = ContactCard::new("Bob");
    card.add_field(field).unwrap();
    let contact =
        Contact::from_import("contact-bob".into(), card, ImportSource::VcardFile, None, 0);
    let contact_id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();

    let mut engine = AppEngine::new(vauchi);
    engine.set_device_capabilities(DeviceCapabilities {
        platform,
        ..Default::default()
    });
    engine.navigate_to(AppScreen::ContactDetail { contact_id });
    let surface_id = SurfaceId::new("contact.test").unwrap();
    let prepared = PreparedSurface::from_screen(surface_id.clone(), 1, &engine.current_screen())
        .expect("the contact screen projects to a generic surface");
    let (tap, choices) = field_row(&prepared, &field_id);
    let mut open = |action: &ActionSpec| -> Opening {
        let user_action: UserAction = prepared
            .reduce(Event::ActionActivated {
                surface_id: surface_id.clone(),
                interaction_id: action.interaction_id.clone(),
            })
            .expect("the row's action reduces to an engine action");
        match engine.handle_action(user_action) {
            ActionResult::OpenUrl { url } => (action.label.clone(), url),
            other => panic!("`{}` must open a link, got {other:?}", action.label),
        }
    };
    let tap = tap.as_ref().map(&mut open);
    let choices = choices.iter().map(&mut open).collect();
    (tap, choices)
}

fn field_row(prepared: &PreparedSurface, field_id: &str) -> (Option<ActionSpec>, Vec<ActionSpec>) {
    fn walk(
        nodes: &[PresentationNode],
        list_id: &str,
    ) -> Option<(Option<ActionSpec>, Vec<ActionSpec>)> {
        nodes.iter().find_map(|node| match node {
            PresentationNode::List { id, rows, .. } if id.as_str() == list_id => {
                let row = rows.first().expect("a field list holds its field's row");
                Some((row.activation.clone(), row.secondary_actions.clone()))
            }
            PresentationNode::Group { children, .. } => walk(children, list_id),
            _ => None,
        })
    }
    let Command::ReplaceSurface { surface } = prepared.command() else {
        panic!("the contact screen projects atomically");
    };
    walk(&surface.nodes, &format!("field_{field_id}"))
        .unwrap_or_else(|| panic!("no row for field `{field_id}`"))
}
