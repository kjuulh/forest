import "../../static/js/plan-output.js";

let approvals = 0;
document.querySelector("[data-approve-form]").addEventListener("submit", (event) => {
  event.preventDefault();
  approvals += 1;
  document.body.dataset.approvals = String(approvals);
});
document.body.dataset.approvals = "0";
document.body.dataset.ready = "true";
