//! The practitioner review pack (plan 2.6 exit gate). Runs every scenario
//! through the app's own use cases and checks the tax against figures worked
//! out by hand. With `REVIEW_PACK=<dir>` it also writes the workbook and the
//! month's GSTR-1 JSON and GSTR-3B workpaper there.

use av_gst_engine::RulePack;
use av_gst_engine::offset::Heads;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_xlsxwriter::{Format, FormatAlign, FormatBorder, Workbook, Worksheet, XlsxError};

use super::*;
use crate::advances::{AdjustAdvanceInput, AdvanceTaxInput};
use crate::gstr3b::Gstr3bView;
use crate::returns::{Gstr1View, TaxTotals};
use crate::tax_override::TaxOverrideInput;

const MONTH: &str = "2026-10";

/// One reviewed scenario and what the app made of it, in paise.
struct Case {
    id: &'static str,
    facts: &'static str,
    working: &'static str,
    taxable: i64,
    /// IGST, CGST, SGST/UTGST, cess.
    tax: [i64; 4],
    total: i64,
    reported: String,
}

fn gstin(state: u8, pan: &str) -> String {
    let first = format!("{state:02}{pan}1Z");
    let c = check_char(&first);
    format!("{first}{c}")
}

async fn party(
    core: &AppCore,
    name: &str,
    kind: &str,
    gst: &str,
    state: Option<u8>,
    pan: Option<&str>,
) -> String {
    let mut p = PartyInput {
        kind: kind.into(),
        gst_type: gst.into(),
        ..customer(name)
    };
    p.state_code = state;
    p.gstin = pan.map(|x| gstin(state.unwrap_or(27), x));
    core.create_party(&ctx(), p).await.expect(name).party.id
}

struct Book {
    core: AppCore,
    cases: Vec<Case>,
}

impl Book {
    #[allow(clippy::too_many_arguments)]
    async fn sale(
        &mut self,
        id: &'static str,
        facts: &'static str,
        working: &'static str,
        input: SalesDocumentInput,
        taxable: i64,
        tax: [i64; 4],
        total: i64,
    ) -> String {
        let v = self
            .core
            .issue_sales_document(&ctx(), None, input, None)
            .await
            .expect(id);
        let d = &v.document;
        let got = [
            d.igst_paise,
            d.cgst_paise,
            d.sgst_paise + d.utgst_paise,
            d.cess_paise,
        ];
        assert_eq!(
            (d.taxable_paise, got, d.total_paise),
            (taxable, tax, total),
            "{id}"
        );
        let mut reported = v.gstr1.label.unwrap_or_default().to_string();
        if v.gstr1.nil_table {
            reported = format!("{reported} Table 8").trim().to_string();
        }
        self.cases.push(Case {
            id,
            facts,
            working,
            taxable,
            tax,
            total,
            reported,
        });
        d.id.clone()
    }

    #[allow(clippy::too_many_arguments)]
    async fn buy(
        &mut self,
        id: &'static str,
        facts: &'static str,
        working: &'static str,
        input: PurchaseDocumentInput,
        taxable: i64,
        tax: [i64; 4],
        total: i64,
        reported: &str,
    ) -> String {
        let v = self
            .core
            .record_purchase(&ctx(), None, input, None)
            .await
            .expect(id);
        let d = &v.document;
        let got = [
            d.igst_paise,
            d.cgst_paise,
            d.sgst_paise + d.utgst_paise,
            d.cess_paise,
        ];
        assert_eq!(
            (d.taxable_paise, got, d.total_paise),
            (taxable, tax, total),
            "{id}"
        );
        self.cases.push(Case {
            id,
            facts,
            working,
            taxable,
            tax,
            total,
            reported: reported.into(),
        });
        d.id.clone()
    }
}

fn october_bill(party: &str, number: &str, line: PurchaseLineInput) -> PurchaseDocumentInput {
    PurchaseDocumentInput {
        supplier_invoice_date: Some("2026-10-05".into()),
        doc_date: "2026-10-06".into(),
        ..bill(party, number, vec![line])
    }
}

#[tokio::test]
async fn review_scenarios_match_hand_worked_figures() {
    let core = core().await;
    set_up(&core).await;
    let reg = core.business_profile(&ctx()).await.unwrap().registrations[0]
        .id
        .clone();
    let mh = party(
        &core,
        "Pune Retail (registered)",
        "customer",
        "regular",
        Some(27),
        Some("AAACP1111A"),
    )
    .await;
    let ka = party(
        &core,
        "Bengaluru Traders (registered)",
        "customer",
        "regular",
        Some(29),
        Some("AAACB2222B"),
    )
    .await;
    let sez = party(
        &core,
        "Hinjawadi SEZ Unit",
        "customer",
        "sez",
        Some(27),
        Some("AAACS3333C"),
    )
    .await;
    let b2c = party(
        &core,
        "Ravi (consumer, Maharashtra)",
        "customer",
        "consumer",
        Some(27),
        None,
    )
    .await;
    let b2c_ka = party(
        &core,
        "Meera (consumer, Karnataka)",
        "customer",
        "consumer",
        Some(29),
        None,
    )
    .await;
    let abroad = party(&core, "London Buyer", "customer", "overseas", None, None).await;
    let sup_mh = party(
        &core,
        "Steel Co (Maharashtra)",
        "supplier",
        "regular",
        Some(27),
        Some("AAACD4444D"),
    )
    .await;
    let sup_ka = party(
        &core,
        "Chip Co (Karnataka)",
        "supplier",
        "regular",
        Some(29),
        Some("AAACE5555E"),
    )
    .await;
    let transporter = party(
        &core,
        "Local Transporter",
        "supplier",
        "unregistered",
        Some(27),
        None,
    )
    .await;
    let purchases = core
        .purchase_accounts(&ctx())
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.system_role.as_deref() == Some("purchases"))
        .unwrap()
        .id;
    let bank = money_account(&core, "bank").await;
    let mut b = Book {
        core,
        cases: Vec::new(),
    };

    let one = |price: &str, rate: &str| vec![line(None, "1", price, rate)];
    let on = "2026-10-10";
    let s1 = b
        .sale(
            "S01",
            "Service ₹10,000 @ 18% to a registered customer in the same state.",
            "CGST 9% = 900; SGST 9% = 900.",
            invoice(&mh, on, one("10000", "18")),
            1_000_000,
            [0, 90_000, 90_000, 0],
            1_180_000,
        )
        .await;
    b.sale(
        "S02",
        "Service ₹10,000 @ 18% to a registered customer in Karnataka.",
        "IGST 18% = 1,800.",
        invoice(&ka, on, one("10000", "18")),
        1_000_000,
        [180_000, 0, 0, 0],
        1_180_000,
    )
    .await;
    b.sale("S03", "Service ₹1,000.50 @ 18% to a consumer in the same state.", "9% of 1,000.50 = 90.045, rounded half up to 90.05 for each of CGST and SGST. 1,180.60 rounded to the rupee = 1,181.",
        invoice(&b2c, on, one("1000.50", "18")), 100_050, [0, 9_005, 9_005, 0], 118_100).await;
    let s4 = b
        .sale(
            "S04",
            "Service ₹1,50,000 @ 18% to a consumer in Karnataka.",
            "IGST 27,000. Invoice value 1,77,000 is above the ₹1,00,000 B2C large limit.",
            invoice(&b2c_ka, on, one("150000", "18")),
            15_000_000,
            [2_700_000, 0, 0, 0],
            17_700_000,
        )
        .await;
    b.sale(
        "S05",
        "Service ₹50,000 @ 5% to a consumer in Karnataka.",
        "IGST 2,500. Below the B2C large limit.",
        invoice(&b2c_ka, on, one("50000", "5")),
        5_000_000,
        [250_000, 0, 0, 0],
        5_250_000,
    )
    .await;
    b.sale(
        "S06",
        "One invoice with ₹10,000 @ 5% and ₹10,000 @ 40%, registered, same state.",
        "CGST 250 + 2,000 = 2,250; SGST the same.",
        invoice(
            &mh,
            on,
            vec![
                line(None, "1", "10000", "5"),
                line(None, "1", "10000", "40"),
            ],
        ),
        2_000_000,
        [0, 225_000, 225_000, 0],
        2_450_000,
    )
    .await;
    b.sale(
        "S07",
        "Price ₹11,800 including GST @ 18%, registered, same state.",
        "Taxable 11,800 × 100 / 118 = 10,000; CGST and SGST 900 each.",
        SalesDocumentInput {
            prices_include_tax: true,
            ..invoice(&mh, on, one("11800", "18"))
        },
        1_000_000,
        [0, 90_000, 90_000, 0],
        1_180_000,
    )
    .await;
    let mut disc = line(None, "10", "1000", "18");
    disc.discount = Some("500".into());
    b.sale(
        "S08",
        "10 × ₹1,000 less ₹500 discount shown on the invoice, @ 18%, registered, same state.",
        "Taxable 9,500; CGST and SGST 855 each.",
        invoice(&mh, on, vec![disc]),
        950_000,
        [0, 85_500, 85_500, 0],
        1_121_000,
    )
    .await;
    let mut exempt = line(None, "1", "5000", "0");
    exempt.tax_category = "exempt".into();
    exempt.gst_rate = None;
    b.sale(
        "S09",
        "Exempt service ₹5,000 to a consumer, same state, on a bill of supply.",
        "No tax. Counts as exempt turnover for rule 42.",
        SalesDocumentInput {
            doc_type: "bill_of_supply".into(),
            ..invoice(&b2c, on, vec![exempt])
        },
        500_000,
        [0; 4],
        500_000,
    )
    .await;
    let export = |zero: bool, party: &str, price: &str| SalesDocumentInput {
        zero_rated: zero,
        ..invoice(party, on, one(price, "18"))
    };
    b.sale(
        "S10",
        "Export of service ₹2,00,000 under LUT.",
        "Zero-rated, no tax charged.",
        export(true, &abroad, "200000"),
        20_000_000,
        [0; 4],
        20_000_000,
    )
    .await;
    b.sale(
        "S11",
        "Export of service ₹1,00,000 @ 18% with payment of IGST.",
        "IGST 18,000.",
        export(false, &abroad, "100000"),
        10_000_000,
        [1_800_000, 0, 0, 0],
        11_800_000,
    )
    .await;
    b.sale(
        "S12",
        "Supply of ₹30,000 to an SEZ unit in the same state under LUT.",
        "Zero-rated, no tax charged.",
        export(true, &sez, "30000"),
        3_000_000,
        [0; 4],
        3_000_000,
    )
    .await;
    b.sale(
        "S13",
        "Service ₹10,000 @ 18% to an SEZ unit in the same state, with payment of tax.",
        "Section 7(5)(b) IGST Act: a supply to an SEZ is inter-state, so IGST 1,800.",
        export(false, &sez, "10000"),
        1_000_000,
        [180_000, 0, 0, 0],
        1_180_000,
    )
    .await;
    let mut cess = line(None, "1", "10000", "18");
    cess.cess_rate = Some("12".into());
    b.sale(
        "S14",
        "₹10,000 @ 18% plus 12% cess, registered, same state (arithmetic check only).",
        "CGST 900, SGST 900, cess 1,200, all on 10,000.",
        invoice(&mh, on, vec![cess]),
        1_000_000,
        [0, 90_000, 90_000, 120_000],
        1_300_000,
    )
    .await;
    let mut hand = line(None, "1", "1000.50", "18");
    hand.tax_override = Some(TaxOverrideInput {
        cgst: Some("90".into()),
        sgst: Some("90".into()),
        ..Default::default()
    });
    b.sale("S15", "As S03 but registered, with tax entered by hand as 90.00 + 90.00 and a reason.", "Entered figures are used; 180.10 calculated is kept beside them. 1,180.50 rounds to 1,181.",
        SalesDocumentInput { tax_override_reason: Some("As agreed on the purchase order".into()), ..invoice(&mh, on, vec![hand]) }, 100_050, [0, 9_000, 9_000, 0], 118_100).await;
    let credit = |against: &str, price: &str| SalesDocumentInput {
        doc_type: "credit_note".into(),
        doc_date: "2026-10-20".into(),
        original_document_id: Some(against.into()),
        reason: Some("Part of the work not done".into()),
        lines: one(price, "18"),
        ..Default::default()
    };
    b.sale(
        "S16",
        "Credit note ₹2,000 @ 18% against S01.",
        "CGST and SGST 180 each, reducing output tax.",
        credit(&s1, "2000"),
        200_000,
        [0, 18_000, 18_000, 0],
        236_000,
    )
    .await;
    b.sale(
        "S17",
        "Credit note ₹10,000 @ 18% against S04 (B2C large).",
        "IGST 1,800, reducing output tax.",
        credit(&s4, "10000"),
        1_000_000,
        [180_000, 0, 0, 0],
        1_180_000,
    )
    .await;

    let pl = |price: &str, rate: &str, itc: Option<&str>| pline(&purchases, price, rate, itc);
    let p1 = b
        .buy(
            "P01",
            "Goods ₹20,000 @ 18% from a registered supplier, same state, full ITC.",
            "CGST and SGST 1,800 each.",
            october_bill(&sup_mh, "SC/1", pl("20000", "18", Some("eligible"))),
            2_000_000,
            [0, 180_000, 180_000, 0],
            2_360_000,
            "4A(5)",
        )
        .await;
    b.buy(
        "P02",
        "Goods ₹10,000 @ 18% from Karnataka, full ITC.",
        "IGST 1,800.",
        october_bill(&sup_ka, "CC/1", pl("10000", "18", Some("eligible"))),
        1_000_000,
        [180_000, 0, 0, 0],
        1_180_000,
        "4A(5)",
    )
    .await;
    let mut blocked = pl("5000", "18", Some("ineligible"));
    blocked.itc_reason = Some("Blocked under section 17(5)".into());
    b.buy(
        "P03",
        "₹5,000 @ 18%, same state, credit blocked under section 17(5).",
        "CGST and SGST 450 each, booked to cost.",
        october_bill(&sup_mh, "SC/2", blocked),
        500_000,
        [0, 45_000, 45_000, 0],
        590_000,
        "Blocked: see table 4 on the GSTR-3B sheet",
    )
    .await;
    let mut partial = pl("10000", "18", Some("partial"));
    partial.itc_reason = Some("Half for personal use".into());
    partial.itc_eligible = Some("900".into());
    b.buy(
        "P04",
        "₹10,000 @ 18%, same state, half for non-business use: ₹900 of ₹1,800 claimed.",
        "450 CGST and 450 SGST claimed, the rest booked to cost.",
        october_bill(&sup_mh, "SC/3", partial),
        1_000_000,
        [0, 90_000, 90_000, 0],
        1_180_000,
        "Part claimed: see table 4 on the GSTR-3B sheet",
    )
    .await;
    let mut common = pl("20000", "18", Some("eligible"));
    common.itc_common = Some(true);
    b.buy(
        "P05",
        "₹20,000 @ 18%, same state, used for both taxable and exempt supplies.",
        "3,600 is common credit (C2); rule 42 reversal D1 = C2 × E ÷ F is on the GSTR-3B sheet.",
        october_bill(&sup_mh, "SC/4", common),
        2_000_000,
        [0, 180_000, 180_000, 0],
        2_360_000,
        "4A(5) and 4B(1)",
    )
    .await;
    let mut freight = pl("10000", "5", Some("eligible"));
    freight.hsn_sac = Some("996511".into());
    b.buy(
        "P06",
        "Freight ₹10,000 @ 5% from an unregistered transporter, marked reverse charge.",
        "CGST and SGST 250 each payable by us in cash; supplier is paid 10,000. Credit taken.",
        PurchaseDocumentInput {
            reverse_charge: true,
            ..october_bill(&transporter, "LR/1", freight)
        },
        1_000_000,
        [0, 25_000, 25_000, 0],
        1_000_000,
        "3.1(d) and 4A(3)",
    )
    .await;
    b.buy(
        "P07",
        "Debit note ₹5,000 @ 18% to the supplier of P01 for goods returned.",
        "CGST and SGST 450 each, reducing credit.",
        PurchaseDocumentInput {
            doc_type: "debit_note".into(),
            doc_date: "2026-10-18".into(),
            original_document_id: Some(p1),
            reason: Some("Goods returned".into()),
            lines: vec![pl("5000", "18", Some("eligible"))],
            ..Default::default()
        },
        500_000,
        [0, 45_000, 45_000, 0],
        590_000,
        "Reduces 4A(5)",
    )
    .await;
    let mut ex = pl("3000", "0", None);
    ex.tax_category = "exempt".into();
    ex.gst_rate = None;
    b.buy(
        "P08",
        "Exempt goods ₹3,000, same state.",
        "No tax.",
        october_bill(&sup_mh, "SC/5", ex),
        300_000,
        [0; 4],
        300_000,
        "Table 5",
    )
    .await;
    b.buy(
        "P09",
        "₹10,000 @ 18%, same state, credit not reviewed yet.",
        "Not claimed until reviewed.",
        october_bill(&sup_mh, "SC/6", pl("10000", "18", None)),
        1_000_000,
        [0, 90_000, 90_000, 0],
        1_180_000,
        "Not in table 4 yet",
    )
    .await;

    // Advances for services.
    let adv = b
        .core
        .create_voucher(
            &ctx(),
            &VoucherInput {
                advance_tax: Some(AdvanceTaxInput {
                    registration_id: reg.clone(),
                    place_of_supply: 27,
                    rate_bp: 1800,
                }),
                ..receipt(&b2c, &bank, "2026-10-12", "11800")
            },
        )
        .await
        .unwrap();
    assert_eq!(adv.advance_tax.as_ref().unwrap().tax_paise, 180_000);
    b.cases.push(Case {
        id: "A01",
        facts: "Advance ₹11,800 received for a service @ 18%, consumer, same state.",
        working: "Tax is inside the amount: taxable 10,000, CGST and SGST 900 each.",
        taxable: 1_000_000,
        tax: [0, 90_000, 90_000, 0],
        total: 1_180_000,
        reported: "Table 11A".into(),
    });
    let inv = b
        .sale(
            "A02",
            "Invoice ₹5,000 @ 18% to that consumer; ₹5,900 of the advance adjusted against it.",
            "Invoice: CGST and SGST 450 each. The same tax on the advance is taken back.",
            invoice(&b2c, "2026-10-15", one("5000", "18")),
            500_000,
            [0, 45_000, 45_000, 0],
            590_000,
        )
        .await;
    let after = b
        .core
        .adjust_advance(
            &ctx(),
            &adv.voucher.id,
            &AdjustAdvanceInput {
                date: "2026-10-16".into(),
                allocations: vec![alloc(&inv, "5900")],
            },
        )
        .await
        .unwrap();
    assert_eq!(after.advance_tax.unwrap().remaining_tax_paise, 90_000);
    b.cases.last_mut().unwrap().reported += "; advance in Table 11B";
    b.core
        .create_voucher(
            &ctx(),
            &VoucherInput {
                voucher_type: "payment".into(),
                purpose: Some("refund".into()),
                refund_of_id: Some(adv.voucher.id.clone()),
                ..receipt(&b2c, &bank, "2026-10-25", "5900")
            },
        )
        .await
        .unwrap();
    let left = b.core.get_voucher(&ctx(), &adv.voucher.id).await.unwrap();
    assert_eq!(left.advance_tax.unwrap().remaining_tax_paise, 0);
    b.cases.push(Case {
        id: "A03",
        facts: "The other ₹5,900 of the advance refunded in the same month.",
        working: "Taxable 5,000, CGST and SGST 450 each taken back.",
        taxable: 500_000,
        tax: [0, 45_000, 45_000, 0],
        total: 590_000,
        reported: "Table 11B (see question 1)".into(),
    });

    let g1 = b.core.gstr1(&ctx(), &reg, MONTH).await.unwrap();
    let g3 = b.core.gstr3b(&ctx(), &reg, MONTH).await.unwrap();
    assert!(
        g3.cross_check.iter().all(|c| c.difference_paise == 0),
        "returns agree"
    );
    // Output tax on the sales above, credit notes deducted; advances net to nil.
    let sign = |c: &Case| match c.id {
        "S16" | "S17" => -1,
        _ => 1,
    };
    let sales: i64 = b
        .cases
        .iter()
        .filter(|c| c.id.starts_with('S') || c.id == "A02")
        .map(|c| sign(c) * c.tax.iter().sum::<i64>())
        .sum();
    assert_eq!(g1.totals.tax_paise, sales);
    assert_eq!(g1.advance_totals.tax_paise, 0);

    if let Some(dir) = std::env::var_os("REVIEW_PACK") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = workbook(&b.cases, &g1, &g3).unwrap();
        std::fs::write(dir.join("GST-review-pack.xlsx"), bytes).unwrap();
        let json = b.core.gstr1_json(&ctx(), &reg, MONTH).await.unwrap().json;
        std::fs::write(dir.join("sample-GSTR1-2026-10.json"), json).unwrap();
        let wp = b.core.gstr3b_xlsx(&ctx(), &reg, MONTH).await.unwrap();
        std::fs::write(dir.join("sample-GSTR3B-2026-10.xlsx"), wp.bytes).unwrap();
    }
}

// ---------------------------------------------------------------------------
// Workbook
// ---------------------------------------------------------------------------

enum Cell {
    T(String),
    M(i64),
    /// Left for the reviewer.
    Blank,
}

fn t(s: impl Into<String>) -> Cell {
    Cell::T(s.into())
}

fn table(
    ws: &mut Worksheet,
    row: &mut u32,
    head: &[&str],
    rows: Vec<Vec<Cell>>,
) -> Result<(), XlsxError> {
    let base = Format::new()
        .set_border(FormatBorder::Thin)
        .set_border_color("#D5D9E0")
        .set_text_wrap()
        .set_align(FormatAlign::Top);
    let h = base.clone().set_bold().set_background_color("#EEF4FF");
    let money = base.clone().set_num_format("#,##0.00");
    let blank = base.clone().set_background_color("#FFFBE6");
    for (i, c) in (0u16..).zip(head) {
        ws.write_string_with_format(*row, i, *c, &h)?;
    }
    *row += 1;
    for r in rows {
        for (i, c) in (0u16..).zip(&r) {
            match c {
                Cell::T(s) => ws.write_string_with_format(*row, i, s, &base)?,
                Cell::M(p) => ws.write_number_with_format(
                    *row,
                    i,
                    Decimal::new(*p, 2).to_f64().unwrap_or_default(),
                    &money,
                )?,
                Cell::Blank => ws.write_blank(*row, i, &blank)?,
            };
        }
        *row += 1;
    }
    *row += 1;
    Ok(())
}

fn section(ws: &mut Worksheet, row: &mut u32, text: &str) -> Result<(), XlsxError> {
    ws.write_string_with_format(*row, 0, text, &Format::new().set_bold().set_font_size(12))?;
    *row += 1;
    Ok(())
}

fn sheet<'a>(
    wb: &'a mut Workbook,
    name: &str,
    widths: &[u16],
    landscape: bool,
) -> Result<&'a mut Worksheet, XlsxError> {
    let ws = wb.add_worksheet();
    ws.set_name(name)?;
    for (i, w) in (0u16..).zip(widths) {
        ws.set_column_width(i, f64::from(*w))?;
    }
    if landscape {
        ws.set_landscape();
    }
    ws.set_print_fit_to_pages(1, 0);
    Ok(ws)
}

const REVIEW: [&str; 3] = ["Agree? (Y/N)", "Correct answer, if not", "Remarks"];

fn with_review(head: &[&'static str]) -> Vec<&'static str> {
    head.iter().copied().chain(REVIEW).collect()
}

fn reviewed(mut r: Vec<Cell>) -> Vec<Cell> {
    r.extend([Cell::Blank, Cell::Blank, Cell::Blank]);
    r
}

fn totals(x: &TaxTotals) -> Vec<Cell> {
    [
        x.taxable_paise,
        x.igst_paise,
        x.cgst_paise,
        x.sgst_paise,
        x.cess_paise,
    ]
    .map(Cell::M)
    .into()
}

fn heads(h: &Heads) -> Vec<Cell> {
    [h.igst, h.cgst, h.sgst, h.cess].map(Cell::M).into()
}

fn pct(bp: u32) -> String {
    format!("{}%", Decimal::new(i64::from(bp), 2).normalize())
}

fn workbook(cases: &[Case], g1: &Gstr1View, g3: &Gstr3bView) -> Result<Vec<u8>, XlsxError> {
    let pack = RulePack::bundled();
    let mut wb = Workbook::new();

    let ws = sheet(&mut wb, "Start here", &[30, 100], false)?;
    ws.write_string_with_format(
        0,
        0,
        "AccountsVU: GST review pack",
        &Format::new().set_bold().set_font_size(16),
    )?;
    let wrap = Format::new().set_text_wrap().set_align(FormatAlign::Top);
    let mut row = 2;
    for (a, b) in [
        (
            "What this is",
            "The tax cases AccountsVU handles, the tax it worked out, and the GSTR-1 and GSTR-3B it prepared from them. We ask you to check them before the app is relied on.",
        ),
        (
            "Where the figures come from",
            "Scenarios, GSTR-1 and GSTR-3B were produced by the app from made-up transactions dated October 2026. Every scenario's tax was also compared with a figure worked out by hand by the developers. No tax professional has reviewed any of it yet.",
        ),
        (
            "The business",
            "A regular, monthly filer in Maharashtra (27), rounding invoices to the rupee.",
        ),
        (
            "How to review",
            "Fill the yellow columns on each sheet. Where you disagree, write the correct answer and the section, rule or notification. Answer the Questions sheet. Sign below.",
        ),
        (
            "Not covered",
            "Composition dealers, quarterly (QRMP) filing, interest and late fee, amendment tables (9A, 9C, 10), GSTR-3B JSON, e-invoice, e-way bill, outward supplies under reverse charge, TCS/TDS, ISD, import of goods.",
        ),
        ("Versions", ""),
    ] {
        ws.write_string_with_format(
            row,
            0,
            a,
            &Format::new().set_bold().set_align(FormatAlign::Top),
        )?;
        let text = if a == "Versions" {
            format!(
                "App {} · rule pack {} · GSTR-1 file format {}",
                env!("CARGO_PKG_VERSION"),
                pack.version,
                g1.format_version
            )
        } else {
            b.to_string()
        };
        ws.write_string_with_format(row, 1, text, &wrap)?;
        row += 1;
    }
    row += 1;
    section(ws, &mut row, "Sign-off")?;
    table(
        ws,
        &mut row,
        &["", "To be filled by the reviewer"],
        [
            "Name",
            "Membership / enrolment no.",
            "Result (accepted / accepted with changes / not accepted)",
            "Date",
            "Signature",
        ]
        .map(|x| vec![t(x), Cell::Blank])
        .into(),
    )?;

    let ws = sheet(
        &mut wb,
        "Scenarios",
        &[7, 46, 46, 13, 12, 12, 12, 12, 13, 26, 12, 24, 30],
        true,
    )?;
    ws.set_freeze_panes(1, 1)?;
    let mut row = 0;
    let head = with_review(&[
        "No.",
        "Facts",
        "How it is worked out",
        "Taxable ₹",
        "IGST ₹",
        "CGST ₹",
        "SGST ₹",
        "Cess ₹",
        "Document total ₹",
        "Reported in",
    ]);
    let rows = cases
        .iter()
        .map(|c| {
            let mut r = vec![t(c.id), t(c.facts), t(c.working), Cell::M(c.taxable)];
            r.extend(c.tax.map(Cell::M));
            r.extend([Cell::M(c.total), t(c.reported.clone())]);
            reviewed(r)
        })
        .collect();
    table(ws, &mut row, &head, rows)?;

    let ws = sheet(
        &mut wb,
        "GSTR-1",
        &[42, 22, 13, 13, 13, 13, 13, 12, 24, 30],
        true,
    )?;
    let mut row = 0;
    let money = ["Taxable ₹", "IGST ₹", "CGST ₹", "SGST ₹", "Cess ₹"];
    let cols = |a: &'static str, b: &'static str| {
        with_review(&[a, b, money[0], money[1], money[2], money[3], money[4]])
    };
    let line = |a: String, b: String, x: &TaxTotals| {
        let mut r = vec![t(a), t(b)];
        r.extend(totals(x));
        reviewed(r)
    };
    section(ws, &mut row, "Tables")?;
    let mut rows: Vec<_> = g1
        .sections
        .iter()
        .map(|s| line(s.title.into(), s.table.into(), &s.totals))
        .collect();
    rows.push(line(
        "Net output tax (invoices less credit notes)".into(),
        String::new(),
        &g1.totals,
    ));
    rows.push(line(
        "Tax on advances, 11A less 11B".into(),
        String::new(),
        &g1.advance_totals,
    ));
    table(ws, &mut row, &cols("Table", "No."), rows)?;
    section(ws, &mut row, "Documents reported one by one")?;
    table(
        ws,
        &mut row,
        &cols("Document", "Section"),
        g1.documents
            .iter()
            .map(|d| {
                line(
                    format!(
                        "{} · {} · {} · {}",
                        d.number, d.party_name, d.place_name, d.kind_label
                    ),
                    d.section.into(),
                    &d.totals,
                )
            })
            .collect(),
    )?;
    section(ws, &mut row, "B2C small (table 7)")?;
    table(
        ws,
        &mut row,
        &cols("Place of supply", "Rate"),
        g1.b2cs
            .iter()
            .map(|x| line(x.place_name.clone(), pct(x.rate_bp), &x.totals))
            .collect(),
    )?;
    section(ws, &mut row, "Advances (table 11)")?;
    table(
        ws,
        &mut row,
        &cols("Table and place of supply", "Rate"),
        g1.advances
            .iter()
            .map(|x| {
                line(
                    format!("{} · {}", x.table, x.place_name),
                    pct(x.rate_bp),
                    &x.totals,
                )
            })
            .collect(),
    )?;
    section(ws, &mut row, "HSN summary (table 12)")?;
    table(
        ws,
        &mut row,
        &cols("HSN/SAC", "Rate"),
        g1.hsn
            .iter()
            .map(|x| {
                line(
                    format!(
                        "{} · {} · {} {}",
                        x.hsn,
                        x.group.to_uppercase(),
                        x.quantity,
                        x.uqc
                    ),
                    pct(x.rate_bp),
                    &x.totals,
                )
            })
            .collect(),
    )?;
    section(ws, &mut row, "Nil, exempt and non-GST (table 8)")?;
    table(
        ws,
        &mut row,
        &with_review(&["Supply", "", "Nil ₹", "Exempt ₹", "Non-GST ₹"]),
        g1.nil
            .iter()
            .map(|x| {
                reviewed(vec![
                    t(x.label),
                    t(""),
                    Cell::M(x.nil_paise),
                    Cell::M(x.exempt_paise),
                    Cell::M(x.non_gst_paise),
                ])
            })
            .collect(),
    )?;

    let ws = sheet(
        &mut wb,
        "GSTR-3B",
        &[60, 14, 13, 13, 13, 13, 12, 24, 30],
        true,
    )?;
    let mut row = 0;
    let cols = with_review(&["Row", money[0], money[1], money[2], money[3], money[4]]);
    let line = |a: &str, taxable: Option<i64>, h: &Heads| {
        let mut r = vec![t(a), taxable.map_or_else(|| t(""), Cell::M)];
        r.extend(heads(h));
        reviewed(r)
    };
    for (title, list, value) in [
        (
            "3.1 Outward supplies and inward on reverse charge",
            &g3.outward,
            true,
        ),
        ("4A Credit available", &g3.itc_available, false),
        ("4B Credit reversed", &g3.itc_reversed, false),
        ("4D Other details", &g3.itc_other, false),
    ] {
        section(ws, &mut row, title)?;
        table(
            ws,
            &mut row,
            &cols,
            list.iter()
                .map(|r| line(r.label, value.then_some(r.taxable_paise), &r.tax))
                .collect(),
        )?;
    }
    section(ws, &mut row, "4C Net credit and rule 42")?;
    table(
        ws,
        &mut row,
        &cols,
        vec![
            line("4C Net credit", None, &g3.itc_net),
            line("Rule 42: common credit C2", None, &g3.rule42.common_credit),
            line(
                "Rule 42: exempt turnover E (taxable column)",
                Some(g3.rule42.exempt_turnover_paise),
                &Heads::default(),
            ),
            line(
                "Rule 42: total turnover F (taxable column)",
                Some(g3.rule42.total_turnover_paise),
                &Heads::default(),
            ),
            line(
                "Rule 42: reversal D1 = C2 × E ÷ F",
                None,
                &g3.rule42.reversal,
            ),
        ],
    )?;
    section(
        ws,
        &mut row,
        "3.2 Inter-state supplies to unregistered persons (taxable and IGST)",
    )?;
    table(
        ws,
        &mut row,
        &cols,
        g3.inter_state
            .iter()
            .map(|r| {
                line(
                    &r.place_name,
                    Some(r.unregistered_taxable_paise),
                    &Heads {
                        igst: r.unregistered_igst_paise,
                        ..Heads::default()
                    },
                )
            })
            .collect(),
    )?;
    section(ws, &mut row, "5 Exempt, nil-rated and non-GST inward")?;
    table(
        ws,
        &mut row,
        &with_review(&["Row", "Inter-state ₹", "Intra-state ₹"]),
        g3.inward_exempt
            .iter()
            .map(|r| {
                reviewed(vec![
                    t(r.label),
                    Cell::M(r.inter_state_paise),
                    Cell::M(r.intra_state_paise),
                ])
            })
            .collect(),
    )?;
    section(
        ws,
        &mut row,
        "6.1 Payment: liability, credit used from each head, cash",
    )?;
    let o = &g3.offset;
    table(
        ws,
        &mut row,
        &with_review(&[
            "Tax",
            "Liability ₹",
            "From IGST ₹",
            "From CGST ₹",
            "From SGST ₹",
            "From cess ₹",
            "Cash ₹",
        ]),
        [
            ("IGST", &o.igst),
            ("CGST", &o.cgst),
            ("SGST", &o.sgst),
            ("Cess", &o.cess),
        ]
        .map(|(n, p)| {
            let mut r = vec![t(n), Cell::M(p.liability)];
            r.extend(heads(&p.by_credit));
            r.push(Cell::M(p.cash));
            reviewed(r)
        })
        .into(),
    )?;
    table(
        ws,
        &mut row,
        &cols,
        vec![
            line("Reverse charge, paid in cash", None, &o.reverse_charge),
            line("Credit carried forward", None, &o.carry_forward),
        ],
    )?;

    let ws = sheet(
        &mut wb,
        "Rates and limits",
        &[34, 16, 14, 14, 60, 12, 24, 30],
        true,
    )?;
    let mut row = 0;
    let src = |id: &str| {
        pack.sources
            .iter()
            .find(|s| s.id == id)
            .map_or(String::new(), |s| s.title.clone())
    };
    let date = |d: Option<chrono::NaiveDate>| d.map_or(String::new(), |d| d.to_string());
    section(ws, &mut row, "Rates the app offers")?;
    table(
        ws,
        &mut row,
        &with_review(&["Note", "Rate", "From", "To", "Source"]),
        pack.rates
            .iter()
            .map(|r| {
                reviewed(vec![
                    t(r.note.clone().unwrap_or_default()),
                    t(r.label.clone()),
                    t(date(r.from)),
                    t(date(r.to)),
                    t(src(&r.source)),
                ])
            })
            .collect(),
    )?;
    section(ws, &mut row, "Limits")?;
    table(
        ws,
        &mut row,
        &with_review(&["Limit", "Amount ₹", "From", "To", "Source"]),
        pack.thresholds
            .iter()
            .map(|r| {
                reviewed(vec![
                    t(if r.key == "b2clInvoiceValue" {
                        "B2C large: invoice value above"
                    } else {
                        &r.key
                    }),
                    Cell::M(r.paise),
                    t(date(r.from)),
                    t(date(r.to)),
                    t(src(&r.source)),
                ])
            })
            .collect(),
    )?;

    let ws = sheet(
        &mut wb,
        "HSN rates",
        &[10, 10, 46, 12, 14, 14, 14, 52, 12, 24, 30],
        true,
    )?;
    ws.set_freeze_panes(1, 0)?;
    let mut row = 0;
    let rows = pack
        .hsn
        .iter()
        .flat_map(|h| h.rates.iter().map(move |r| (h, r)))
        .map(|(h, r)| {
            let rate = match r.category.as_str() {
                "taxable" => pct(r.bp),
                c => c.replace('_', "-"),
            };
            reviewed(vec![
                t(h.code.clone()),
                t(h.kind.as_str()),
                t(h.description.clone()),
                t(rate),
                t(date(r.from)),
                t(date(r.to)),
                t(if h.conditional { "Depends" } else { "" }),
                t(src(&r.source)),
            ])
        })
        .collect();
    table(
        ws,
        &mut row,
        &with_review(&[
            "HSN/SAC",
            "Kind",
            "Description",
            "Rate",
            "From",
            "To",
            "Conditional",
            "Source",
        ]),
        rows,
    )?;

    let ws = sheet(&mut wb, "Questions", &[6, 80, 60, 12, 24, 30], true)?;
    let mut row = 0;
    let qs = [
        (
            "An advance with tax paid is refunded. Should the reversal go in table 11B, or reduce table 11A when both happen in the same month? And if the refund comes in a later month?",
            "11B, gross, in the month of the refund; 11A is left as received.",
        ),
        (
            "An advance received and adjusted against an invoice in the same month: report both 11A and 11B, or neither?",
            "Reports both, which net to nil.",
        ),
        (
            "Tax on an advance uses the rate and place of supply the user picks, with the tax inside the amount. Is 18% the right fallback when the rate isn't known (rule 50 proviso), and IGST when the place isn't known?",
            "The user must choose both; 18% is preselected.",
        ),
        (
            "Is the receipt voucher (rule 50) and refund voucher (rule 51) complete? The voucher has no separate description of the service: the narration is printed if the user typed one.",
            "Narration only, optional.",
        ),
        (
            "Tax entered by hand by an owner or accountant is reported as entered, even if it differs from rate × value. Acceptable, and is a limit needed?",
            "Any amount up to the taxable value, CGST = SGST, reason required.",
        ),
        (
            "CGST and SGST are each rounded half up to the paisa per line, then totalled.",
            "Yes; the invoice total is rounded to the rupee with a round-off line.",
        ),
        (
            "Credit blocked under section 17(5) and part-eligible credit: is the presentation in 4A, 4B and 4D right?",
            "See the GSTR-3B sheet, scenarios P03 and P04.",
        ),
        (
            "Is rule 42 applied on the right turnover (E and F), provisionally each month with no D2 (5%) and no annual true-up?",
            "D1 = C2 × E ÷ F only.",
        ),
        (
            "Reverse charge applies only when the user marks a bill. Should the app suggest it for any supply?",
            "Not suggested.",
        ),
        (
            "Which HSN digits should be required, and by which turnover?",
            "Any 4, 6 or 8 digit HSN, or 6 digit SAC, is accepted.",
        ),
        (
            "In the HSN summary (table 12), exports are grouped under B2C with consumers. Should they be under B2B?",
            "B2C.",
        ),
        (
            "B2C large compares the total invoice value, tax included, with the limit.",
            "Yes.",
        ),
        (
            "An advance from an SEZ customer in the same state: the app splits its tax by place of supply, so CGST and SGST. Invoices to an SEZ use IGST. Should the advance too?",
            "CGST and SGST on the advance; not yet aligned with invoices.",
        ),
        (
            "Is credit on a reverse-charge bill from an unregistered supplier correctly placed in 4A(3)?",
            "Yes, 4A(3); 3.1(d) for the liability.",
        ),
    ];
    let rows = (1..)
        .zip(qs)
        .map(|(i, (q, a)): (i32, _)| reviewed(vec![t(i.to_string()), t(q), t(a)]))
        .collect();
    table(
        ws,
        &mut row,
        &with_review(&["No.", "Question", "What the app does today"]),
        rows,
    )?;

    wb.save_to_buffer()
}
