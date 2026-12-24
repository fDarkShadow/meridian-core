"use strict";

const token = location.hash.slice(1);
const element = (id) => document.getElementById(id);

function show(title, message = "") {
  element("title").textContent = title;
  element("message").textContent = message;
  element("form").hidden = true;
  element("deadline").textContent = "";
}

async function call(path, body) {
  const response = await fetch(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  return { status: response.status, body: await response.json().catch(() => ({})) };
}

function make(tag, properties = {}, children = []) {
  const node = Object.assign(document.createElement(tag), properties);
  node.append(...children);
  return node;
}

// One control for each simple property. Anything else is written as JSON.
function field(name, schema, required) {
  const title = schema.title ?? name;
  let input;
  let read;
  if (Array.isArray(schema.enum)) {
    input = make("select", {}, schema.enum.map((value) => make("option", { textContent: value })));
    read = () => schema.enum[input.selectedIndex];
  } else if (schema.type === "boolean") {
    input = make("input", { type: "checkbox" });
    return { node: make("label", {}, [input, " ", title]), read: () => input.checked };
  } else if (schema.type === "number" || schema.type === "integer") {
    input = make("input", { type: "number", step: schema.type === "integer" ? "1" : "any", required });
    read = () => (input.value === "" ? undefined : Number(input.value));
  } else if (schema.type === "string") {
    input = make("textarea", { required, maxLength: schema.maxLength ?? 10000 });
    read = () => (input.value === "" && !required ? undefined : input.value);
  } else {
    input = make("textarea", { required, placeholder: "JSON" });
    read = () => (input.value === "" ? undefined : JSON.parse(input.value));
  }
  return { node: make("label", {}, [title, input]), read };
}

function build(shape) {
  const properties = shape.properties ?? {};
  const required = new Set(shape.required ?? []);
  // `approved` is the decision itself, so it becomes the two buttons.
  const decides = properties.approved?.type === "boolean" && required.has("approved");
  const fields = Object.entries(properties)
    .filter(([name]) => !(decides && name === "approved"))
    .map(([name, schema]) => [name, field(name, schema, required.has(name))]);
  const whole = Object.keys(properties).length === 0 ? field("Answer", {}, false) : null;
  const buttons = decides
    ? [
        make("button", { value: "yes", textContent: "Approve" }),
        make("button", { value: "no", textContent: "Reject" }),
      ]
    : [make("button", { textContent: "Send" })];
  const problem = make("p", { className: "error" });
  const form = element("form");
  form.replaceChildren(
    ...fields.map(([, { node }]) => node),
    ...(whole ? [whole.node] : []),
    problem,
    make("div", { className: "buttons" }, buttons),
  );
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    problem.textContent = "";
    let payload = {};
    try {
      if (whole) payload = whole.read() ?? null;
      for (const [name, { read }] of fields) {
        const value = read();
        if (value !== undefined) payload[name] = value;
      }
    } catch {
      problem.textContent = "This is not valid JSON.";
      return;
    }
    if (decides) payload.approved = event.submitter?.value === "yes";
    buttons.forEach((button) => { button.disabled = true; });
    try {
      const { status, body } = await call("/v1/signals", { token, payload });
      if (status === 200 && body.accepted) return show("Thank you", "Your answer was sent.");
      if (status === 200) return show("Too late", "This question no longer waits for an answer.");
      problem.textContent = body.error ?? "The answer was refused.";
    } catch {
      problem.textContent = "The server cannot be reached. Try again.";
    }
    buttons.forEach((button) => { button.disabled = false; });
  });
  form.hidden = false;
}

async function start() {
  if (!token) return show("This link is incomplete");
  const { status, body } = await call("/v1/signals/question", { token });
  if (status === 404) return show("Nothing to answer", "Someone answered already, or it is too late.");
  if (status !== 200) return show("This link does not work");
  show(body.workflow, body.message ?? "This workflow waits for your answer.");
  build(body.expected_payload_shape ?? {});
  element("deadline").textContent = `Until ${new Date(body.wait_deadline).toLocaleString()}`;
}

start().catch(() => show("The server cannot be reached", "Reload the page to try again."));
