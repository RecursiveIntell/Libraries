// Build with the published 0.2.1 writer and the unpacked 0.3.0 candidate.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use old::{LedgerEntryBuilder as Builder, SupportState};

    let a = Builder::new(1, None).add_claim("cl", "source", "span", "claim text")?;
    let b = Builder::new(2, Some(a.entry_digest.clone())).add_support_judgment(
        "judgment",
        "cl",
        "bundle",
        SupportState::Supported,
        "fixture",
    )?;
    let c = Builder::new(3, Some(b.entry_digest.clone()))
        .add_proof_debt_consumed("budget", "debit", 100, "fixture", false)?;
    let d = Builder::new(4, Some(c.entry_digest.clone()))
        .add_proof_debt_replenished("budget", "credit", 25, "fixture")?;
    let head = d.entry_digest.clone();
    let old_entries = [a, b, c, d];
    old::verify_ledger(&old_entries, &old::ExpectedLedgerHead::new(4, head.clone()))?;
    let stream = old_entries
        .iter()
        .map(old::serialize_entry)
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    let mut entries = new::parse_ledger_entries(&stream)?;
    let expected = new::ExpectedLedgerHead::new(4, head.clone());
    new::verify_ledger(&entries, &expected)?;
    assert!(new::verify_ledger(&entries[..3], &expected).is_err());
    let changed = new::parse_ledger_entries(&stream.replace("claim text", "tampered"))?;
    assert!(new::verify_ledger(&changed, &expected).is_err());
    let next = new::LedgerEntryBuilder::new(5, Some(head)).add_claim(
        "next",
        "source",
        "span-2",
        "appended by 0.3",
    )?;
    let extended = new::ExpectedLedgerHead::new(5, next.entry_digest.clone());
    entries.push(next);
    new::verify_ledger(&entries, &extended)?;
    println!("Verified 0.2.1 replay, truncation and tamper rejection, and 0.3.0 append");
    Ok(())
}
