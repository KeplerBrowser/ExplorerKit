// Return the write closure as an isolated, controller-owned remote object.
// No DOM property or page message carries the choice or its arguments.
const doc = document;
const origin = globalThis.origin;
const entry = navigation.currentEntry;
function active() {
    return window === top && doc === document && doc.visibilityState === "visible" &&
        isSecureContext && location.protocol === "https:" && location.href === source &&
        globalThis.origin === expected && location.origin === expected &&
        entry && entry === navigation.currentEntry;
}
if (!active()) return "none";
const selected = candidate();
if (!selected) return "none";
const { form, username, password, destination } = selected;
function current() {
    if (!active() || username.form !== form || password.form !== form) return false;
    const now = candidate();
    return now?.form === form && now.username === username &&
        now.password === password && now.destination === destination;
}
return (user, secret) => {
    // Page handlers may change the form synchronously. Never read a field
    // value back, undo a visible write, submit or retry.
    for (const [input, value] of [[username, user], [password, secret]]) {
        if (!current()) return input === username ? "stale" : "partial";
        input.value = value;
        input.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        if (!current()) return "partial";
        input.dispatchEvent(new Event("change", { bubbles: true }));
    }
    return current() ? "filled" : "partial";
};
