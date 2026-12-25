// tells Nodget the page is still open, so it can stop once it is not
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
// a screen reader talks about the new page first, so say the answer after that
const answer = document.getElementById("answer");
if (answer) setTimeout(() => (answer.textContent = answer.textContent), 1000);
