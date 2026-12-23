function editable(input) {
    if (!input.isConnected || input.ownerDocument !== doc || input.readOnly ||
        input.matches(":disabled") || input.closest("[inert]") ||
        !input.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return false;
    const rect = input.getBoundingClientRect();
    const left = Math.max(rect.left, 0), right = Math.min(rect.right, innerWidth);
    const top = Math.max(rect.top, 0), bottom = Math.min(rect.bottom, innerHeight);
    return left < right && top < bottom &&
        doc.elementFromPoint((left + right) / 2, (top + bottom) / 2) === input;
}

// Form controls named "action", "method", etc. can shadow form properties.
const property = (form, key) => Reflect.get(HTMLFormElement.prototype, key, form);
function candidate() {
    let login;
    for (const form of doc.querySelectorAll("form")) {
        if (!(form instanceof HTMLFormElement)) continue;
        const match = loginFor(form);
        if (!match) continue;
        if (login) return;
        login = match;
    }
    return login;
}

function loginFor(form) {
    // The native collection includes external controls and excludes other owners.
    const fields = [...property(form, "elements")];
    const passwords = fields.filter(el => el instanceof HTMLInputElement && el.type === "password");
    if (passwords.length !== 1) return;
    const password = passwords[0];
    if (password.autocomplete !== "current-password" || !editable(password)) return;
    const names = fields.filter(el => el instanceof HTMLInputElement &&
        (el.type === "text" || el.type === "email") &&
        (el.autocomplete === "username" || el.autocomplete === "username webauthn"));
    if (names.length !== 1 || !editable(names[0])) return;
    // Accept only the two exact roles above. Other controls can declare a
    // credential role inside a token list, e.g. "section-b username".
    for (const field of fields) {
        if (field === names[0] || field === password) continue;
        const tokens = field.getAttribute("autocomplete")?.toLowerCase().split(/\s+/);
        if (tokens?.some(token =>
            ["username", "current-password", "new-password", "one-time-code"].includes(token))) return;
    }
    // Image submitters are deliberately absent from HTMLFormElement.elements.
    const overrides = doc.querySelectorAll("[formaction],[formmethod],[formtarget]");
    if ([...overrides].some(el => el.form === form)) return;
    const action = URL.parse(property(form, "action"));
    if (!action || property(form, "method") !== "post" || action.protocol !== "https:" ||
        action.origin !== origin || action.username || action.password ||
        !["", "_self"].includes(property(form, "target")) || doc.querySelector("base[target]")) return;
    return { form, username: names[0], password, destination: action.href };
}
