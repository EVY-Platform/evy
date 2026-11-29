[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Phase 3: Connected services

See [Completion criteria](roadmap.md#phase-3-connected-services) in the roadmap.

## How to reach a service provider

1. **Public API.** Use a documented, authorised API when available, including an open commerce or vertical booking protocol the service provider already speaks (such as UCP, ACP, TOMP-API, OSDM, OCTO, OpenActive or OpenDelivery). Record the connector for reuse.
2. **MCP.** MCP is a standard way for a service to offer tools to an assistant. Use the service provider's MCP tools if they cover the task.
3. **Agent-ready website.** Some websites publish actions an assistant can call directly in the page, using WebMCP. Use those where offered, noting browser support is still split.
4. **API discovery.** Only when the user asks, investigate undocumented interfaces
5. **Phone call.** With your permission, EVY can call a provider, such as a restaurant. EVY introduces itself as an AI assistant and confirms only the booking or order you authorised.
6. **Browser automation.** If a website is available, use browser automation with LLM. But let the user know this may be slow and expensive
7. **Android automation.** As a last resort, if a mobile app is the only option, test agent-controlled emulators. ut let the user know this may be slow and expensive

## Research remaining

- Which service providers will participate, and what would they gain?
- Who will maintain the connectors when their interfaces change?
- Which commerce and vertical booking protocols work reliably from a home box behind NAT without needing a public webhook server? (Some candidates, including UCP and Poppy, still expect a fetchable HTTPS agent profile or metadata URL; this needs further research.)
- How should EVY sign outbound requests (`RFC 9421` with post-quantum algorithm agility) and record user payment consent (`AP2` or `Poppy`) across independent providers?
- Test using 2 providers in the same domain. Compare their offers, choose one, complete the task and handle an update and a failure. Repeat through the same app with the other provider. Check a feature only one provider offers.
- Replay a saved connector without a model where possible. Compare time, cost and maintenance with permitted browser automation.
- Test outbound HTTP signing (`RFC 9421` + `RFC 9530`) and NAT behaviour for candidate protocols (polling or SSE vs lightweight static profile relays) before committing to an external commerce stack.

Candidates · [Service connectors and commerce](tools.md#service-connectors-and-commerce) · [Payments](tools.md#payments) · [Phones](tools.md#phones)
