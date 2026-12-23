// Explicitly enabled main documents only. Track one submitter and form by
// identity. No input observation or control contents cross this world.
if (window !== top || !isSecureContext || location.protocol !== "https:" ||
    globalThis.origin !== location.origin) return;
globalThis.stopReview?.();
const doc = document, origin = location.origin;
const controller = new AbortController();
const options = {capture: true, signal: controller.signal};
let attempt;
const reset = () => { attempt = undefined; };
globalThis.stopReview = () => { controller.abort(); reset(); };
addEventListener("pagehide", globalThis.stopReview, options);
// WebKit flattens duplicate names. Even disabled duplicates are ambiguous.
// Check at submit and again after the host has decided navigation policy.
function unambiguous({form, username, password}) {
    if (!username.name || !password.name || username.name === password.name) return false;
    for (const field of property(form, "elements")) {
        if (field !== username && field !== password &&
            (field.name === username.name || field.name === password.name)) return false;
    }
    return true;
}
addEventListener("submit", event => {
    reset();
    if (!event.isTrusted || event.defaultPrevented) return;
    const login = candidate();
    if (!login || event.target !== login.form || !unambiguous(login)) return;
    const {username, password} = login;
    const u = username.name, p = password.name;
    attempt = {login, event, u, p};
}, options);
navigation.addEventListener("navigate", event => {
    const saved = attempt;
    reset();
    if (!saved || !event.isTrusted || !event.userInitiated ||
        saved.event.defaultPrevented || event.destination.url !== saved.login.destination ||
        (event.sourceElement !== saved.login.form && event.sourceElement !== saved.event.submitter) ||
        !event.sourceElement) return;
    attempt = {...saved, navigation: event};
}, options);
function submitted() {
    const saved = attempt;
    reset();
    if (!saved?.navigation || saved.navigation.defaultPrevented ||
        saved.navigation.signal.aborted || doc !== document || origin !== globalThis.origin) return;
    const {login, u, p} = saved;
    const now = candidate();
    if (now?.form !== login.form || now.username !== login.username ||
        now.password !== login.password || now.destination !== login.destination ||
        now.username.name !== u || now.password.name !== p) return;
    if (!unambiguous(now)) return;
    return JSON.stringify([origin, now.destination, u, p]);
}
// A login this script cannot vouch for, such as one with a one-time code or sent by
// a script, still replaces the password last reviewed. Say so with an empty string.
// "Show password" turns the field into a text input, which only its role gives away.
const PASSWORD = "input[type=password i], input[autocomplete*=password i]";
globalThis.review = () => submitted() ?? (doc.querySelector(PASSWORD) ? "" : undefined);
