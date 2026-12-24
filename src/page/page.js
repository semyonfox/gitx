// tells GitX the page is still open, so it can stop once it is not
const alive = () => fetch("alive", { method: "POST" }).catch(() => {});
alive();
setInterval(alive, 20000);
// an update can take a while, and a second click would do it twice
for (const form of document.querySelectorAll("form")) {
  form.addEventListener("submit", () => {
    const button = form.querySelector("button");
    button.setAttribute("aria-busy", "true");
    setTimeout(() => (button.disabled = true));
  });
}
// a screen reader starts at the answer, not at the top
document.querySelector("[role=status]")?.focus();
