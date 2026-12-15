(function () {
  if (window.__foragePlanOutput) return;
  window.__foragePlanOutput = true;

  var FOCUSABLE = "button:not([hidden]), input, [tabindex='0']";

  function revealToggles() {
    document.querySelectorAll("[data-plan-expand][hidden]").forEach(function (button) {
      button.hidden = false;
    });
  }

  function expandedToggle() {
    return document.querySelector('[data-plan-expand][aria-expanded="true"]');
  }

  function setExpanded(button, expanded) {
    var box = document.getElementById(button.getAttribute("aria-controls"));
    if (!box) return;
    box.toggleAttribute("data-expanded", expanded);
    var backdrop = box.parentElement.querySelector(":scope > [data-plan-backdrop]");
    if (backdrop) backdrop.hidden = !expanded;
    button.setAttribute("aria-expanded", String(expanded));
    button.textContent = expanded ? "Exit full screen" : "Full screen";
    box.setAttribute("role", expanded ? "dialog" : "group");
    if (expanded) {
      box.setAttribute("aria-modal", "true");
      var text = box.querySelector("pre");
      if (text) text.focus();
    } else {
      box.removeAttribute("aria-modal");
      button.focus();
    }
  }

  function keepFocusInside(event, box) {
    var focusable = Array.prototype.slice.call(box.querySelectorAll(FOCUSABLE));
    if (!focusable.length) return;
    var first = focusable[0];
    var last = focusable[focusable.length - 1];
    var inside = box.contains(document.activeElement);
    if (event.shiftKey && (!inside || document.activeElement === first)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (!inside || document.activeElement === last)) {
      event.preventDefault();
      first.focus();
    }
  }

  document.addEventListener("click", function (event) {
    var button = event.target.closest("[data-plan-expand]");
    if (button) {
      setExpanded(button, button.getAttribute("aria-expanded") !== "true");
      return;
    }
    var expanded = expandedToggle();
    if (expanded && event.target.closest("[data-plan-backdrop]")) setExpanded(expanded, false);
  });

  document.addEventListener("keydown", function (event) {
    var button = expandedToggle();
    if (!button) return;
    if (event.key === "Escape") {
      event.preventDefault();
      setExpanded(button, false);
    } else if (event.key === "Tab") {
      keepFocusInside(event, document.getElementById(button.getAttribute("aria-controls")));
    }
  });

  revealToggles();
  document.addEventListener("sedx:load", revealToggles);
})();
