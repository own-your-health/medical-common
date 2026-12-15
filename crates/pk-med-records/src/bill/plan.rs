//! A payment plan as an R4 `Contract` (`DESIGN.md` §1.10): one per plan,
//! built by a producer with [`Plan::contract`] and read by a store with
//! [`Plan::read`].
//!
//! A plan is a promise of payments and is in no balance and no payment total.
//! Money that was paid is a `PaymentReconciliation`, which a paid installment
//! may name.

use serde_json::{json, Map, Number, Value};
use sha2::{Digest, Sha256};

use super::{money, CURRENCY};

/// The code system of `Contract.type`.
pub const CONTRACT_TYPE_SYSTEM: &str = "urn:pk-med:contract-type";
/// The code of a payment plan in [`CONTRACT_TYPE_SYSTEM`].
pub const PAYMENT_PLAN: &str = "payment-plan";
/// The code system of `term[].asset[].type`: `bills`, `terms`, `installments`.
pub const PLAN_PART_SYSTEM: &str = "urn:pk-med:plan-part";
/// The code system of the figures in the `terms` part.
pub const PLAN_AMOUNT_SYSTEM: &str = "urn:pk-med:plan-amount";
/// The code system of the `terms` part's `periodType`.
pub const PLAN_FREQUENCY_SYSTEM: &str = "urn:pk-med:plan-frequency";
/// The code system of the `terms` part's `context`: how the plan is paid.
pub const PLAN_METHOD_SYSTEM: &str = "urn:pk-med:plan-method";
/// The code system of an installment's state.
pub const INSTALLMENT_STATE_SYSTEM: &str = "urn:pk-med:installment-state";
/// The extension on an installment that names the payment that paid it.
pub const INSTALLMENT_PAYMENT: &str = "urn:pk-med:installment-payment";
/// The code system of an installment's place: `first`, `next`, `last`.
pub const INSTALLMENT_ROLE_SYSTEM: &str = "urn:pk-med:installment-role";

/// Where a plan is in its life, as `Contract.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlanStatus {
    /// Proposed, not agreed.
    Offered,
    /// Agreed. A plan that is behind is still this.
    Executed,
    /// Ended as planned.
    Terminated,
    /// Stopped early.
    Cancelled,
}

impl PlanStatus {
    const ALL: [PlanStatus; 4] = [
        PlanStatus::Offered,
        PlanStatus::Executed,
        PlanStatus::Terminated,
        PlanStatus::Cancelled,
    ];

    /// The R4 `contract-status` code.
    pub fn code(self) -> &'static str {
        match self {
            PlanStatus::Offered => "offered",
            PlanStatus::Executed => "executed",
            PlanStatus::Terminated => "terminated",
            PlanStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_code(code: &str) -> Option<PlanStatus> {
        PlanStatus::ALL.into_iter().find(|s| s.code() == code)
    }
}

/// How often an installment falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Frequency {
    Weekly,
    Biweekly,
    /// Twice a month.
    Semimonthly,
    Monthly,
}

impl Frequency {
    const ALL: [Frequency; 4] = [
        Frequency::Weekly,
        Frequency::Biweekly,
        Frequency::Semimonthly,
        Frequency::Monthly,
    ];

    /// The code in [`PLAN_FREQUENCY_SYSTEM`].
    pub fn code(self) -> &'static str {
        match self {
            Frequency::Weekly => "weekly",
            Frequency::Biweekly => "biweekly",
            Frequency::Semimonthly => "semimonthly",
            Frequency::Monthly => "monthly",
        }
    }

    pub fn from_code(code: &str) -> Option<Frequency> {
        Frequency::ALL.into_iter().find(|f| f.code() == code)
    }
}

/// Which installment of the plan one is, where the source says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Role {
    First,
    /// The next one to be paid, when the statement was made.
    Next,
    Last,
}

impl Role {
    const ALL: [Role; 3] = [Role::First, Role::Next, Role::Last];

    /// The code in [`INSTALLMENT_ROLE_SYSTEM`].
    pub fn code(self) -> &'static str {
        match self {
            Role::First => "first",
            Role::Next => "next",
            Role::Last => "last",
        }
    }

    pub fn from_code(code: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.code() == code)
    }
}

/// What became of one installment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InstallmentState {
    /// Not paid yet, and not missed.
    Scheduled,
    /// The source says it was paid.
    Paid,
    /// The source says it was not paid when it was due.
    Missed,
}

impl InstallmentState {
    const ALL: [InstallmentState; 3] = [
        InstallmentState::Scheduled,
        InstallmentState::Paid,
        InstallmentState::Missed,
    ];

    /// The code in [`INSTALLMENT_STATE_SYSTEM`].
    pub fn code(self) -> &'static str {
        match self {
            InstallmentState::Scheduled => "scheduled",
            InstallmentState::Paid => "paid",
            InstallmentState::Missed => "missed",
        }
    }

    pub fn from_code(code: &str) -> Option<InstallmentState> {
        InstallmentState::ALL.into_iter().find(|s| s.code() == code)
    }
}

/// A plan's resource id. A producer has two ways to one, here, so every
/// producer and every release writes the same id for the same plan.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlanId(String);

impl PlanId {
    /// From the site's own number for the plan, when it is known to stay the
    /// same from statement to statement. `system` is the one `Plan::number`
    /// carries.
    pub fn from_number(system: &str, number: &str) -> PlanId {
        PlanId::digest(&["number", system, number])
    }

    /// From facts no payment changes, for a site without such a number:
    /// `patient` and `account` are the references' ids, `start` when the plan
    /// starts, and `count` (installments in all) and `total` what the site
    /// states of them. Never what is left, missed or next. A producer passes
    /// the same of the two in every statement: one that comes and goes would
    /// change the id.
    /// A plan without a stated start date has no such id, and is a `Skip`.
    pub fn from_facts(
        patient: &str,
        account: &str,
        start: &Day,
        count: Option<u32>,
        total: Option<&Number>,
    ) -> PlanId {
        PlanId::digest(&[
            "facts",
            patient,
            account,
            start.as_str(),
            &count.map(|n| n.to_string()).unwrap_or_default(),
            &total.map(plain).unwrap_or_default(),
        ])
    }

    /// `plan-` and 24 hex digits of SHA-256 over `parts`, each as its length
    /// in bytes, a colon and its text, so no two lists run into one.
    fn digest(parts: &[&str]) -> PlanId {
        let mut h = Sha256::new();
        for part in parts {
            h.update(format!("{}:{part}", part.len()));
        }
        let hex: String = h
            .finalize()
            .iter()
            .take(12)
            .map(|b| format!("{b:02x}"))
            .collect();
        PlanId(format!("plan-{hex}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `40.00`, `40.0` and `40` as one text.
fn plain(n: &Number) -> String {
    let text = n.to_string();
    if text.contains('.') && !text.contains(['e', 'E']) {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

/// A day of the calendar, `YYYY-MM-DD`. Installments are matched by it, so
/// nothing else can be one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(String);

impl Day {
    pub fn new(raw: &str) -> Option<Day> {
        let b = raw.as_bytes();
        let shaped = b.len() == 10
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                _ => c.is_ascii_digit(),
            });
        if !shaped {
            return None;
        }
        let part = |from: usize, to: usize| raw[from..to].parse::<u32>().ok();
        let (y, m, d) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let last = match m {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return None,
        };
        (y > 0 && (1..=last).contains(&d)).then(|| Day(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A card's last four digits: no more of a card's number fits in one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Last4(String);

impl Last4 {
    pub fn new(raw: &str) -> Option<Last4> {
        (raw.len() == 4 && raw.bytes().all(|b| b.is_ascii_digit())).then(|| Last4(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The card that pays a plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Card {
    pub last4: Option<Last4>,
}

impl Card {
    pub fn new(last4: Option<Last4>) -> Card {
        Card { last4 }
    }
}

/// One installment the source gives. Set the fields of a default one.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Installment {
    /// Its number in the plan as the source prints it, only where it does.
    pub number: Option<String>,
    /// `next` and `last` both, on one installment, when it is both.
    pub roles: Vec<Role>,
    pub state: Option<InstallmentState>,
    pub amount: Option<Number>,
    /// As the source states it. Never worked out.
    pub date: Option<Day>,
    /// The `PaymentReconciliation/<id>` that paid it, where the source says.
    pub payment: Option<String>,
}

impl Installment {
    /// `None` for one of which nothing is known: R4 allows no empty element.
    fn item(&self) -> Option<Value> {
        if *self == Installment::default() {
            return None;
        }
        let mut v = Map::new();
        if let Some(payment) = &self.payment {
            v.insert(
                "extension".into(),
                json!([{"url": INSTALLMENT_PAYMENT, "valueReference": {"reference": payment}}]),
            );
        }
        let codings: Vec<Value> = self
            .state
            .iter()
            .map(|s| json!({"system": INSTALLMENT_STATE_SYSTEM, "code": s.code()}))
            .chain(
                self.roles
                    .iter()
                    .map(|r| json!({"system": INSTALLMENT_ROLE_SYSTEM, "code": r.code()})),
            )
            .collect();
        if !codings.is_empty() {
            v.insert("entityCodeableConcept".into(), json!({"coding": codings}));
        }
        if let Some(n) = &self.number {
            v.insert("identifier".into(), json!({"value": n}));
        }
        if let Some(amount) = &self.amount {
            v.insert("net".into(), money(amount.clone()));
        }
        if let Some(date) = &self.date {
            v.insert("paymentDate".into(), date.as_str().into());
        }
        Some(Value::Object(v))
    }

    fn read(v: &Value) -> Option<Installment> {
        let concept = &v["entityCodeableConcept"];
        let read = Installment {
            number: text(&v["identifier"]["value"]),
            roles: list(&concept["coding"])
                .filter(|c| c["system"] == INSTALLMENT_ROLE_SYSTEM)
                .filter_map(|c| c["code"].as_str().and_then(Role::from_code))
                .collect(),
            state: code_in(concept, INSTALLMENT_STATE_SYSTEM).and_then(InstallmentState::from_code),
            amount: amount(&v["net"]),
            date: day(&v["paymentDate"]),
            payment: extension(v, INSTALLMENT_PAYMENT)
                .and_then(|e| text(&e["valueReference"]["reference"])),
        };
        (read != Installment::default()).then_some(read)
    }
}

/// A payment plan. Each figure is the source's own, and `None` where it gives
/// none: no producer works one out. Set the fields of a [`Plan::new`] one.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Plan {
    /// The resource id, the same in every statement that shows the plan.
    pub id: PlanId,
    /// The site's number for it, with the CLI's system for such numbers.
    pub number: Option<(String, String)>,
    /// `None` when the site's word does not clearly name one of these.
    pub status: Option<PlanStatus>,
    /// The site's own word for where the plan stands, as given.
    pub site_status: Option<String>,
    /// `Patient/<id>`.
    pub patient: String,
    /// `Organization/<id>` of the provider.
    pub provider: Option<String>,
    /// `Invoice/<id>` of each bill on it, or `Account/<id>` when the source
    /// does not say which bills.
    pub bills: Vec<String>,
    /// When the plan starts (its first installment's date when the source
    /// gives no other) and its last installment's date, as stated.
    pub first_date: Option<Day>,
    pub last_date: Option<Day>,
    pub frequency: Option<Frequency>,
    /// The frequency in the source's words.
    pub frequency_text: Option<String>,
    /// Whether the site charges each installment by itself.
    pub automatic: bool,
    /// The card that pays it.
    pub card: Option<Card>,
    /// What the plan covers in all.
    pub total: Option<Number>,
    /// What is left to pay on it.
    pub remaining: Option<Number>,
    /// Each installment's amount, but perhaps the last one's.
    pub regular: Option<Number>,
    /// Installments in all, and left.
    pub count: Option<u32>,
    pub left: Option<u32>,
    pub missed_count: Option<u32>,
    pub missed_amount: Option<Number>,
    /// The installments the source lists, which may be some of them.
    pub installments: Vec<Installment>,
}

impl Plan {
    /// A plan with nothing but what every one has.
    pub fn new(id: PlanId, patient: impl Into<String>) -> Plan {
        Plan {
            id,
            number: None,
            status: None,
            site_status: None,
            patient: patient.into(),
            provider: None,
            bills: Vec::new(),
            first_date: None,
            last_date: None,
            frequency: None,
            frequency_text: None,
            automatic: false,
            card: None,
            total: None,
            remaining: None,
            regular: None,
            count: None,
            left: None,
            missed_count: None,
            missed_amount: None,
            installments: Vec::new(),
        }
    }

    /// The `Contract`, without `meta`, which the producer adds.
    pub fn contract(&self) -> Value {
        let mut v = Map::new();
        v.insert("resourceType".into(), "Contract".into());
        v.insert("id".into(), self.id.as_str().into());
        if let Some((system, value)) = &self.number {
            v.insert(
                "identifier".into(),
                json!([{"system": system, "value": value}]),
            );
        }
        if let Some(status) = self.status {
            v.insert("status".into(), status.code().into());
        }
        v.insert("subject".into(), json!([{"reference": self.patient}]));
        if let Some(provider) = &self.provider {
            v.insert("author".into(), json!({"reference": provider}));
        }
        v.insert("type".into(), concept(CONTRACT_TYPE_SYSTEM, PAYMENT_PLAN));

        let mut term = Map::new();
        let mut applies = Map::new();
        for (key, date) in [("start", &self.first_date), ("end", &self.last_date)] {
            if let Some(date) = date {
                applies.insert(key.into(), date.as_str().into());
            }
        }
        if !applies.is_empty() {
            term.insert("applies".into(), applies.into());
        }
        // R4 requires an offer, and one that says something.
        term.insert("offer".into(), json!({"text": "payment plan"}));
        let bills: Vec<Value> = self
            .bills
            .iter()
            .map(|b| json!({"entityReference": {"reference": b}}))
            .collect();
        let installments: Vec<Value> = self
            .installments
            .iter()
            .filter_map(Installment::item)
            .collect();
        let mut assets = Vec::new();
        if !bills.is_empty() {
            assets.push(json!({"type": [concept(PLAN_PART_SYSTEM, "bills")], "valuedItem": bills}));
        }
        assets.extend(self.terms());
        if !installments.is_empty() {
            assets.push(json!({
                "type": [concept(PLAN_PART_SYSTEM, "installments")],
                "valuedItem": installments,
            }));
        }
        if !assets.is_empty() {
            term.insert("asset".into(), assets.into());
        }
        v.insert("term".into(), json!([term]));
        Value::Object(v)
    }

    fn terms(&self) -> Option<Value> {
        let mut v = Map::new();
        let methods: Vec<Value> = [("automatic", self.automatic), ("card", self.card.is_some())]
            .into_iter()
            .filter(|(_, said)| *said)
            .map(|(code, _)| concept(PLAN_METHOD_SYSTEM, code))
            .collect();
        if !methods.is_empty() {
            let mut context = Map::new();
            context.insert("code".into(), methods.into());
            if let Some(last4) = self.card.as_ref().and_then(|c| c.last4.as_ref()) {
                context.insert("text".into(), last4.as_str().into());
            }
            v.insert("context".into(), json!([context]));
        }
        let mut period = Map::new();
        if let Some(f) = self.frequency {
            period = match concept(PLAN_FREQUENCY_SYSTEM, f.code()) {
                Value::Object(o) => o,
                _ => period,
            };
        }
        if let Some(words) = &self.frequency_text {
            period.insert("text".into(), words.clone().into());
        }
        if !period.is_empty() {
            v.insert("periodType".into(), json!([period]));
        }
        let mut figures: Vec<Value> = [
            ("total", None, None, &self.total),
            ("remaining", None, None, &self.remaining),
            ("installment", self.count, self.regular.as_ref(), &None),
            ("left", self.left, None, &None),
            ("missed", self.missed_count, None, &self.missed_amount),
        ]
        .into_iter()
        .filter(|(_, n, each, net)| n.is_some() || each.is_some() || net.is_some())
        .map(|(code, n, each, net)| {
            let mut item = Map::new();
            item.insert(
                "entityCodeableConcept".into(),
                concept(PLAN_AMOUNT_SYSTEM, code),
            );
            if let Some(n) = n {
                item.insert("quantity".into(), json!({"value": n}));
            }
            if let Some(each) = each {
                item.insert("unitPrice".into(), money(each.clone()));
            }
            if let Some(net) = net {
                item.insert("net".into(), money(net.clone()));
            }
            Value::Object(item)
        })
        .collect();
        if let Some(word) = &self.site_status {
            let mut status = concept(PLAN_AMOUNT_SYSTEM, "site-status");
            status["text"] = word.clone().into();
            figures.push(json!({"entityCodeableConcept": status}));
        }
        if !figures.is_empty() {
            v.insert("valuedItem".into(), figures.into());
        }
        if v.is_empty() {
            return None;
        }
        v.insert("type".into(), json!([concept(PLAN_PART_SYSTEM, "terms")]));
        Some(Value::Object(v))
    }

    /// The plan a `Contract` holds. `None` for another resource, a Contract of
    /// another type, and one without an id or a patient. A part it cannot
    /// read is left out.
    pub fn read(contract: &Value) -> Option<Plan> {
        let of_type = code_in(&contract["type"], CONTRACT_TYPE_SYSTEM) == Some(PAYMENT_PLAN);
        if contract["resourceType"] != "Contract" || !of_type {
            return None;
        }
        let patient = list(&contract["subject"])
            .filter_map(|s| s["reference"].as_str())
            .find(|r| r.starts_with("Patient/"))?;
        let mut plan = Plan::new(PlanId(text(&contract["id"])?), patient);
        plan.status = contract["status"].as_str().and_then(PlanStatus::from_code);
        plan.number = list(&contract["identifier"])
            .find_map(|i| Some((text(&i["system"])?, text(&i["value"])?)));
        plan.provider = text(&contract["author"]["reference"]);
        for term in list(&contract["term"]) {
            plan.first_date = plan.first_date.or_else(|| day(&term["applies"]["start"]));
            plan.last_date = plan.last_date.or_else(|| day(&term["applies"]["end"]));
            for asset in list(&term["asset"]) {
                let part = list(&asset["type"]).find_map(|t| code_in(t, PLAN_PART_SYSTEM));
                let items = list(&asset["valuedItem"]);
                match part {
                    Some("bills") => plan
                        .bills
                        .extend(items.filter_map(|i| text(&i["entityReference"]["reference"]))),
                    Some("installments") => {
                        plan.installments
                            .extend(items.filter_map(Installment::read));
                    }
                    Some("terms") => plan.read_terms(asset),
                    _ => {}
                }
            }
        }
        Some(plan)
    }

    fn read_terms(&mut self, asset: &Value) {
        for context in list(&asset["context"]) {
            for code in list(&context["code"]) {
                match code_in(code, PLAN_METHOD_SYSTEM) {
                    Some("automatic") => self.automatic = true,
                    Some("card") => {
                        self.card = Some(Card::new(context["text"].as_str().and_then(Last4::new)));
                    }
                    _ => {}
                }
            }
        }
        for period in list(&asset["periodType"]) {
            self.frequency = code_in(period, PLAN_FREQUENCY_SYSTEM).and_then(Frequency::from_code);
            self.frequency_text = text(&period["text"]);
        }
        for item in list(&asset["valuedItem"]) {
            let net = amount(&item["net"]);
            let n = item["quantity"]["value"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok());
            match code_in(&item["entityCodeableConcept"], PLAN_AMOUNT_SYSTEM) {
                Some("total") => self.total = net,
                Some("remaining") => self.remaining = net,
                Some("installment") => {
                    self.count = n;
                    self.regular = amount(&item["unitPrice"]);
                }
                Some("left") => self.left = n,
                Some("site-status") => {
                    self.site_status = text(&item["entityCodeableConcept"]["text"]);
                }
                Some("missed") => {
                    self.missed_count = n;
                    self.missed_amount = net;
                }
                _ => {}
            }
        }
    }
}

fn concept(system: &str, code: &str) -> Value {
    json!({"coding": [{"system": system, "code": code}]})
}

fn code_in<'a>(concept: &'a Value, system: &str) -> Option<&'a str> {
    list(&concept["coding"])
        .find(|c| c["system"] == system)
        .and_then(|c| c["code"].as_str())
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn day(v: &Value) -> Option<Day> {
    v.as_str().and_then(Day::new)
}

/// A `Money` in [`CURRENCY`]; one in another currency is not read as it.
fn amount(v: &Value) -> Option<Number> {
    let number = v["value"].as_number()?;
    (v["currency"] == CURRENCY).then(|| number.clone())
}

fn extension<'a>(v: &'a Value, url: &str) -> Option<&'a Value> {
    list(&v["extension"]).find(|e| e["url"] == url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../fixtures/payment-plan.json");

    fn number(text: &str) -> Option<Number> {
        Some(serde_json::from_str(text).unwrap())
    }

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).unwrap()
    }

    fn d(raw: &str) -> Day {
        Day::new(raw).unwrap()
    }

    fn id() -> PlanId {
        PlanId::from_number("urn:example:plan", "0000-1")
    }

    fn installment(state: InstallmentState, amount: &str, date: Option<&str>) -> Installment {
        Installment {
            state: Some(state),
            amount: number(amount),
            date: date.map(d),
            ..Installment::default()
        }
    }

    fn plan() -> Plan {
        use InstallmentState::{Missed, Paid, Scheduled};
        let mut paid = installment(Paid, "8.25", Some("2020-01-08"));
        paid.number = Some("1".into());
        paid.roles = vec![Role::First];
        paid.payment = Some("PaymentReconciliation/payment-1".into());
        let mut next = installment(Scheduled, "8.25", Some("2020-02-05"));
        next.roles = vec![Role::Next];
        let mut last = installment(Scheduled, "7.00", Some("2020-03-04"));
        last.roles = vec![Role::Last];
        Plan {
            number: Some(("urn:example:plan".into(), "0000-1".into())),
            status: Some(PlanStatus::Executed),
            site_status: Some("Behind".into()),
            provider: Some("Organization/example".into()),
            bills: vec!["Invoice/bill-1".into(), "Invoice/bill-2".into()],
            first_date: Some(d("2020-01-08")),
            last_date: Some(d("2020-03-04")),
            frequency: Some(Frequency::Biweekly),
            frequency_text: Some("Every 2 weeks".into()),
            automatic: true,
            card: Some(Card::new(Last4::new("0000"))),
            total: number("40.00"),
            remaining: number("31.75"),
            regular: number("8.25"),
            count: Some(5),
            left: Some(4),
            missed_count: Some(1),
            missed_amount: number("8.25"),
            installments: vec![
                paid,
                installment(Missed, "8.25", Some("2020-01-22")),
                next,
                installment(Scheduled, "8.25", None),
                last,
            ],
            ..Plan::new(id(), "Patient/example")
        }
    }

    #[test]
    fn a_plan_is_the_contract_of_the_fixture_and_reads_back() {
        assert_eq!(plan().contract(), fixture());
        assert_eq!(Plan::read(&fixture()), Some(plan()));
    }

    #[test]
    fn what_the_source_does_not_give_is_not_there() {
        let mut bare = Plan::new(id(), "Patient/example");
        bare.installments = vec![Installment::default()];
        let v = bare.contract();
        assert_eq!(
            v["term"],
            json!([{"offer": {"text": "payment plan"}}]),
            "R4 allows no empty element"
        );
        for key in ["identifier", "author", "status"] {
            assert!(v.get(key).is_none(), "{key}");
        }
        bare.installments.clear();
        assert_eq!(Plan::read(&v), Some(bare));
    }

    #[test]
    fn a_site_word_without_an_r4_status_is_kept() {
        let mut plan = Plan::new(id(), "Patient/example");
        plan.site_status = Some("Pending".into());
        let v = plan.contract();
        assert!(v.get("status").is_none());
        assert_eq!(Plan::read(&v), Some(plan));
    }

    #[test]
    fn the_next_installment_that_is_the_last_is_one_item() {
        let mut plan = Plan::new(id(), "Patient/example");
        plan.installments = vec![Installment {
            roles: vec![Role::Next, Role::Last],
            ..Installment::default()
        }];
        let v = plan.contract();
        let items = v["term"][0]["asset"][0]["valuedItem"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].get("paymentDate").is_none());
        assert_eq!(Plan::read(&v), Some(plan));
    }

    /// The encoding is a contract: a new one gives every stored plan a twin.
    #[test]
    fn ids_are_these() {
        assert_eq!(id().as_str(), "plan-ab6e85a21c9f01d27b72348b");
        let total = number("40.00");
        let facts = |count: Option<u32>, total: Option<&Number>| {
            PlanId::from_facts("patient-1", "account-6", &d("2020-01-08"), count, total)
        };
        assert_eq!(
            facts(Some(5), total.as_ref()).as_str(),
            "plan-dc05fa4b001ef2945e3efce5"
        );
        // A site that states no total, or neither, still has an id.
        assert_eq!(
            facts(Some(5), None).as_str(),
            "plan-09b7de3fdc639ef87aa435e5"
        );
        let all = [
            facts(Some(5), total.as_ref()),
            facts(Some(5), None),
            facts(None, None),
            facts(Some(6), None),
            PlanId::from_facts("patient-1", "account-2", &d("2020-01-08"), Some(5), None),
            PlanId::from_facts("patient-1", "account-6", &d("2020-01-09"), Some(5), None),
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| a != b), "{i}");
        }
        // One amount, however the site spells it.
        for spelled in ["40", "40.0"] {
            assert_eq!(facts(Some(5), number(spelled).as_ref()), all[0]);
        }
    }

    #[test]
    fn a_payment_leaves_the_id_as_it_was() {
        // Two statements of one plan, without a total: one more is paid.
        let statement = |left: u32, remaining: &str, missed: Option<u32>, next: &str| {
            let (start, count) = (d("2020-01-08"), Some(5));
            let id = PlanId::from_facts("patient-1", "account-6", &start, count, None);
            let mut plan = Plan::new(id, "Patient/patient-1");
            plan.first_date = Some(start);
            plan.count = count;
            plan.left = Some(left);
            plan.remaining = number(remaining);
            plan.missed_count = missed;
            plan.installments = vec![Installment {
                roles: vec![Role::Next],
                date: Some(d(next)),
                ..Installment::default()
            }];
            plan.contract()
        };
        let before = statement(4, "31.75", Some(1), "2020-02-05");
        let after = statement(3, "23.50", None, "2020-02-19");
        assert_ne!(before, after);
        assert_eq!(before["id"], after["id"]);
    }

    #[test]
    fn a_day_is_one_of_the_calendar() {
        for raw in ["2020-02-29", "2020-12-31"] {
            assert_eq!(Day::new(raw).unwrap().as_str(), raw);
        }
        for raw in [
            "2021-02-29",
            "2020-13-01",
            "2020-1-08",
            "01/08/2020",
            "2020-01-08T00:00:00Z",
            "2020-01-0\u{664}",
            "",
        ] {
            assert_eq!(Day::new(raw), None, "{raw}");
        }
        let mut v = fixture();
        *v.pointer_mut("/term/0/applies/start").unwrap() = json!("Jan 8, 2020");
        assert_eq!(Plan::read(&v).unwrap().first_date, None);
    }

    #[test]
    fn no_more_of_a_card_than_its_last_four() {
        for raw in ["00000000", "000", "x000", "**** 0000", ""] {
            assert_eq!(Last4::new(raw), None, "{raw}");
        }
        let mut v = fixture();
        *v.pointer_mut("/term/0/asset/1/context/0/text").unwrap() = json!("0000000000000000");
        let read = Plan::read(&v).unwrap();
        assert_eq!(read.card, Some(Card::new(None)));
        assert!(!read.contract().to_string().contains("00000000"));
        // A card whose digits the site does not print.
        assert_eq!(Plan::read(&read.contract()), Some(read));
    }

    #[test]
    fn an_installments_number_is_as_printed() {
        let mut plan = Plan::new(id(), "Patient/example");
        plan.installments = vec![Installment {
            number: Some("03 of 12".into()),
            ..Installment::default()
        }];
        assert_eq!(Plan::read(&plan.contract()), Some(plan));
    }

    #[test]
    fn another_contract_is_no_plan() {
        for (path, value) in [
            ("/resourceType", json!("Invoice")),
            ("/type/coding/0/system", json!("urn:other")),
            ("/subject/0/reference", json!("Group/1")),
            ("/id", Value::Null),
        ] {
            let mut v = fixture();
            *v.pointer_mut(path).unwrap() = value;
            assert_eq!(Plan::read(&v), None, "{path}");
        }
    }

    #[test]
    fn an_amount_in_another_currency_is_not_read() {
        let mut v = fixture();
        *v.pointer_mut("/term/0/asset/1/valuedItem/0/net/currency")
            .unwrap() = json!("EUR");
        let read = Plan::read(&v).unwrap();
        assert_eq!((read.total, read.remaining), (None, number("31.75")));
    }

    #[test]
    fn every_code_reads_back() {
        for s in PlanStatus::ALL {
            assert_eq!(PlanStatus::from_code(s.code()), Some(s));
        }
        for f in Frequency::ALL {
            assert_eq!(Frequency::from_code(f.code()), Some(f));
        }
        for r in Role::ALL {
            assert_eq!(Role::from_code(r.code()), Some(r));
        }
        for s in InstallmentState::ALL {
            assert_eq!(InstallmentState::from_code(s.code()), Some(s));
        }
    }
}
