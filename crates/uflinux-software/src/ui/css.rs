//! The application stylesheet.
//!
//! libadwaita is the theme layer, so almost everything a software centre shows is
//! already drawn: the sidebar rows, the preference groups, the toasts, the empty
//! states and the stack transitions are all Adwaita's. What is left here is the
//! three things this app has that libadwaita has no opinion about — the row, the
//! icon well that stands in for a missing icon, and the strip that says a job is
//! running.
//!
//! Two rules keep this file small, both borrowed from the file manager's identical
//! file. A rule belongs here only if it styles a class this crate's own code sets:
//! never a widget's position in a tree, which is the selector that silently stops
//! matching when a widget is swapped for another. And text colour, font size and
//! weight come from the theme's own classes (`.title`, `.subtitle`, `.dim-label`,
//! `.warning`) rather than from here, because a rule that duplicates the theme is
//! a rule that has to be maintained.
//!
//! The CSS is a string rather than a compiled `GResource`: a resource would mean a
//! `glib-compile-resources` step and a second install path for nine rules, and it
//! would make the binary depend on where it was installed.

/// The rules. Every selector names a class this crate adds.
pub const CSS: &str = r"
.ufs-sidebar { background: var(--sidebar-bg-color); color: var(--sidebar-fg-color); }
.ufs-page { padding: 18px; }
.ufs-grid { background: transparent; padding: 2px; }
.ufs-grid child { background: var(--card-bg-color); border-radius: 12px; padding: 12px; margin: 4px; min-height: 57px; }
.ufs-grid child:hover, .ufs-grid child:selected { background: var(--view-bg-color); }
button.ufs-feature { background: var(--card-bg-color); padding: 14px; border-radius: 15px; min-height: 64px; }
button.ufs-feature:hover { background: var(--view-bg-color); }
.ufs-screenshot { background: var(--card-bg-color); border-radius: 12px; }
button.ufs-hero { background: color-mix(in srgb, var(--accent-bg-color) 20%, var(--card-bg-color)); min-height: 160px; }
/* The store's lists. The theme gives a selected row no corner at all, which reads
   as a square block in a list of applications; the list rounds it and adds the
   padding the theme's 2px does not. Scoped to `.ufs-list` so it cannot reach the
   sidebar's own rows, whose radius `.navigation-sidebar` already sets. */
.ufs-list row {
    padding: 3px 6px;
}
.ufs-list row:selected {
    border-radius: 8px;
}
/* The icon well. A fixed square with a faint plate, so a row whose upstream never
   published artwork is exactly as wide and as tall as one whose artwork arrived:
   the missing icon has to look like the design, not like a broken image. */
box.ufs-icon {
    min-width: 48px;
    min-height: 48px;
    border-radius: 12px;
    background-color: alpha(currentColor, 0.05);
}
box.ufs-icon-large {
    min-width: 96px;
    min-height: 96px;
    border-radius: 20px;
}
/* The category cards on the Explore page. They are buttons, so hover and active
   states come from the theme; what is left to say is that a card is a plate
   rather than a flat label. */
button.ufs-card {
    min-width: 150px;
    padding: 12px;
    border-radius: 12px;
    background-color: alpha(currentColor, 0.035);
}
/* The strip above the page while a job runs, and while a refresh runs. Same
   treatment the file manager gives its job strip: a hairline and a faint plate,
   so it reads as chrome belonging to the header rather than as content. */
box.ufs-jobs {
    border-bottom: 1px solid alpha(currentColor, 0.12);
    background-color: alpha(currentColor, 0.03);
    padding: 6px 12px;
}
progressbar.ufs-job {
    min-width: 200px;
}
/* The classifier's sentence: the store admitting how it decided an apk package is
   an application. Muted, because it explains a decision rather than making one. */
label.ufs-classified {
    opacity: 0.72;
    font-size: 0.9em;
}
box.ufs-empty {
    padding: 42px;
}
";

/// Install the stylesheet for the current display.
///
/// Called from `activate`, not before: a provider needs a display to attach to and
/// GTK has not opened one until the application is up. Safe to call per window —
/// re-adding the same rules is a no-op as far as GTK is concerned, and cheaper
/// than tracking whether it happened.
pub fn install() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}
