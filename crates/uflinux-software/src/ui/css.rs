//! Theme-aware surfaces for the storefront. Typography and controls use Adwaita.

pub const CSS: &str = r"
.ufs-sidebar { background: var(--sidebar-bg-color); color: var(--sidebar-fg-color); }
.ufs-count { background: var(--accent-bg-color); color: var(--accent-fg-color); border-radius: 999px; padding: 2px 7px; }
.ufs-page { padding: 18px 22px; }
.ufs-grid { background: transparent; padding: 2px; }
.ufs-grid child, button.ufs-feature {
  color: var(--card-fg-color);
  background: var(--card-bg-color);
  border-radius: 16px;
  padding: 14px;
  box-shadow: 0 1px 3px alpha(black, .10), inset 0 0 0 1px alpha(currentColor,.05);
}
.ufs-grid child { margin: 5px; min-height: 60px; }
button.ufs-feature { font-weight: normal; }
button.ufs-small { min-height: 62px; }
.ufs-grid child:hover, button.ufs-feature:hover {
  box-shadow: inset 0 0 0 2px alpha(var(--accent-color),.62), 0 2px 5px alpha(black,.1);
}
.ufs-grid child:selected { box-shadow: inset 0 0 0 2px var(--accent-color); }
button.ufs-hero {
  background: linear-gradient(140deg, color-mix(in srgb,var(--accent-bg-color) 25%,var(--card-bg-color)),var(--card-bg-color));
  padding: 20px;
}
button.ufs-secondary { background: linear-gradient(120deg,color-mix(in srgb,#a56de2 21%,var(--card-bg-color)),var(--card-bg-color)); }
button.ufs-tertiary { background: linear-gradient(120deg,color-mix(in srgb,#24b59b 20%,var(--card-bg-color)),var(--card-bg-color)); }
.ufs-feature-preview, .ufs-screenshot { border-radius: 10px; }
.ufs-screenshot { background: var(--card-bg-color); }
.ufs-list { background: transparent; padding: 2px; }
.ufs-list row {
  padding: 12px 14px;
  margin: 4px 2px;
  color: var(--card-fg-color);
  background: var(--card-bg-color);
  border-radius: 14px;
  box-shadow: 0 1px 3px alpha(black, .10), inset 0 0 0 1px alpha(currentColor,.05);
}
.ufs-list row:hover { box-shadow: inset 0 0 0 2px alpha(var(--accent-color),.62); }
.ufs-management { padding: 0 14px 12px; }
box.ufs-icon { min-width: 48px; min-height: 48px; }
box.ufs-icon-large { min-width: 80px; min-height: 80px; }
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
