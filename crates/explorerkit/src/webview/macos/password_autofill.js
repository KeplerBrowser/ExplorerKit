// The caller supplies this fixed function body to a fresh application world.
// Only the single reply to this invocation can supply values.
const doc = document;
const origin = globalThis.origin;
if (!isSecureContext || location.protocol !== "https:" || origin !== location.origin) return "none";

const selected = candidate();
if (!selected) return "none";
const { form, username, password, destination } = selected;
let leftPage = false;
const leave = () => { leftPage = true; };
addEventListener("pagehide", leave, { once: true });
function current() {
    if (leftPage || doc !== document || globalThis.origin !== origin ||
        username.form !== form || password.form !== form) return false;
    const now = candidate();
    return now?.form === form && now.username === username &&
        now.password === password && now.destination === destination;
}
try {
    const values = await window.webkit.messageHandlers.explorerkitPasswordAutofill.postMessage(origin);
    if (!values) return "stale";
    // Always write the captured nodes. Each event can synchronously replace
    // either field. Never read a password back or try to undo a visible write.
    for (const [input, value] of [[username, values[0]], [password, values[1]]]) {
        if (!current()) return input === username ? "stale" : "partial";
        input.value = value;
        input.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        if (!current()) return "partial";
        input.dispatchEvent(new Event("change", { bubbles: true }));
    }
    return current() ? "filled" : "partial";
} finally {
    removeEventListener("pagehide", leave);
}
