// Lumen: lets userChrome.css style Firefox and lets the window be see-through where the chrome
// is, so Lumen's glass shows behind the toolbars (session/firefox/install.sh).
user_pref("toolkit.legacyUserProfileCustomizations.stylesheets", true);
user_pref("widget.transparent-windows", true);
user_pref("browser.tabs.inTitlebar", 1);
