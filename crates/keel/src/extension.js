// keel pi extension: registers keel_submit from the raw JSON schema in
// $KEEL_SPEC, writes the submitted result to $KEEL_RESULT, and enforces the
// node's tool allowlist on every tool call (MCP calls from codemode scripts
// included, which is what makes codemode safe to load). When the node may
// ask (spec.ask), it also registers keel_ask: the agent's question is
// written to $KEEL_QUESTION (one per attempt, exclusively), and the attempt
// ends waiting for the person's answer, which arrives as the next prompt.
// After a question, tool calls the gate sees are blocked with `terminate`,
// ending the batch on the next turn that calls a tool — but pi rejects some
// calls before the gate ever runs (an unknown tool, invalid arguments),
// without ending the batch, so the attempt can live on until keel's
// timeout; keel then treats the written question as the attempt's end when
// pi exits or times out.
import { readFileSync, writeFileSync } from "fs";

export default function (pi) {
  const spec = JSON.parse(readFileSync(process.env.KEEL_SPEC, "utf8"));

  // A tool is allowed when it is keel_submit or one of the node's `tools`
  // (`codemode`/`tool_search` arrive there for MCP nodes), or an MCP tool
  // `mcp__<normalized server>__<tool>` of a listed server whose `<tool>`
  // matches one of its patterns (`*` matches any run of characters). Once
  // keel_ask has written a question, every later tool call this gate sees
  // is blocked with `terminate`, ending the batch on the next turn that
  // calls a tool. Calls pi rejects before the gate (an unknown tool,
  // invalid arguments) do not end the batch; keel's timeout is what ends
  // the attempt then, and it honors the written question.
  const norm = (s) => s.replace(/[^A-Za-z0-9_]/g, "_");
  const glob = (p) => new RegExp("^" + p.split("*").map((part) => norm(part)).join(".*") + "$");
  const named = new Set(["keel_submit", ...(spec.tools ?? [])]);
  if (spec.ask) named.add("keel_ask");
  const servers = Object.entries(spec.mcp ?? {}).map(([server, patterns]) => ({
    prefix: `mcp__${norm(server)}__`,
    patterns: patterns.map(glob),
  }));
  const allowed = (name) =>
    named.has(name) ||
    servers.some(
      ({ prefix, patterns }) =>
        name.startsWith(prefix) && patterns.some((re) => re.test(name.slice(prefix.length)))
    );
  // Set by keel_ask's successful exclusive write: one question per attempt.
  let questionWritten = false;
  pi.on("tool_call", (event) =>
    questionWritten
      ? {
          block: true,
          reason: "keel: a question is waiting for the person; end your turn",
          terminate: true,
        }
      : allowed(event.toolName)
        ? undefined
        : { block: true, reason: `keel: tool '${event.toolName}' is not allowed in this node` }
  );

  pi.registerTool({
    name: "keel_submit",
    label: "Submit result",
    description:
      "Submit the final result of this task. Call it exactly once, as your last action.",
    promptSnippet: "Submit the final result of the task",
    promptGuidelines: [
      "Finish every task by calling keel_submit with the exit that describes the outcome and the output the schema asks for.",
    ],
    parameters: {
      type: "object",
      properties: {
        exit: { type: "string", enum: spec.exits },
        output: spec.output_schema,
      },
      required: ["exit", "output"],
      additionalProperties: false,
    },
    async execute(_id, params) {
      writeFileSync(process.env.KEEL_RESULT, JSON.stringify(params));
      return {
        content: [{ type: "text", text: "Result submitted." }],
        details: undefined,
        terminate: true,
      };
    },
  });

  if (spec.ask) {
    pi.registerTool({
      name: "keel_ask",
      label: "Ask the person",
      description:
        "Ask the person running this workflow a question only they can answer. Their answer arrives as your next message.",
      promptSnippet: "Ask the person a question only they can answer",
      promptGuidelines: [
        "Call keel_ask only for a decision or a fact that the task, the repository and your tools cannot give you. Ask one clear question; offer options when the answer is a choice.",
      ],
      parameters: {
        type: "object",
        properties: {
          question: { type: "string", minLength: 1 },
          options: { type: "array", items: { type: "string", minLength: 1 }, minItems: 2 },
        },
        required: ["question"],
        additionalProperties: false,
      },
      async execute(_id, params) {
        // Exclusive: a parallel second keel_ask (pi runs a batch's tool
        // calls concurrently) must not overwrite the first question.
        try {
          writeFileSync(process.env.KEEL_QUESTION, JSON.stringify(params), { flag: "wx" });
        } catch (e) {
          if (e.code !== "EEXIST") throw e;
          return {
            content: [
              {
                type: "text",
                text: "Only one question can wait at a time; this one was not sent. Ask it after the answer to the first.",
              },
            ],
            details: undefined,
            terminate: true,
          };
        }
        questionWritten = true;
        return {
          content: [{ type: "text", text: "Question sent; the answer arrives as your next message." }],
          details: undefined,
          terminate: true,
        };
      },
    });
  }
}
