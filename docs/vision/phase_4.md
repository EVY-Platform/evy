[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](phase_1.md#pi-and-hermes)

# Phase 4: People and markets

See [Completion criteria](roadmap.md#phase-4-people-and-markets) in the roadmap.

## Research remaining

- DNS-free public-key discovery (`PKARR`, already embedded in `Iroh`)
- Freenet WebAssembly contracts enforcing monotonic versions and withdrawal tombstones
- Salted-hash commitments for private fields (borrowed from `tbDEX`, so a pickup address can be scrubbed after handover without breaking a signed receipt)
- Domain-neutral exchange terms (`Valueflows`)
- Herd-private credential revocation (`W3C Bitstring Status List` / `IETF Token Status List`)
- Bridge to `Nostr Open Markets`.
- How should peers reconcile two valid edits made offline from the same revision? How will a peer recognise the owner’s replacement key after a loss?
- Which identity, insurance, payment and dispute arrangements does each activity need?
- How should EVY handle cross-network dispute arbitration and portable proof that the buyer authorised a payment, where no mature, rail-agnostic open HTTP standard exists yet?
- Which duties fall to EVY, each service provider and each participant in the market where it operates?
- How does each catalogue decide which listings to index and when to stop displaying spam or stale listings?
- For activities such as rides with strangers, how can participants check eligibility and insurance while keeping ID documents private?
- Do sellers gain customers without a subsidy?
- Test sharing free/busy times between two people without disclosing their calendar entries. Check expiry and revocation.
- Publish a secondhand item once on the EVY marketplace. Find it in one app and share it through another. Confirm the buyer can contact the seller directly to arrange pickup.
- Share one of two listings through UCP and take the seller offline. From an independent UCP client, search for both and look up the shared item by ID. Verify that only the shared listing is visible. Reconnect the seller and verify that a signed price change and a later withdrawal reach the client.
- Have two buyers make offers for one surfboard. Try to approve both at once from two seller devices. Repeat with automatic acceptance and one unit in stock. In each case, verify one confirmed sale. Drop the confirmation and retry the winning purchase. The buyer should see the same order and a single charge.
- Order an item for delivery from an external provider. Check that the buyer sees any fees before paying. Simulate a failed delivery, contact the provider through its usual support channel and verify that the buyer receives the refund.
- Publish a listing to a Freenet catalogue, take the publisher offline and read it from another node. Edit it from a second seller device with the same signing key. Verify that a peer accepts the signed edit and withdrawal, rejects an edit signed by someone else, and rejects a replay of the price from before the withdrawal. Measure node RAM and power on a low-memory ARM board. Compare with `Nostr Open Markets` and with signed JSON over HTTPS, and test formal verification (`Quint`) on the offline edit and withdrawal state machine.

Candidates · [Calendars](tools.md#calendars) · [Identity and listings](tools.md#identity-and-listings) · [Service connectors and commerce](tools.md#service-connectors-and-commerce) · [Payments](tools.md#payments)
