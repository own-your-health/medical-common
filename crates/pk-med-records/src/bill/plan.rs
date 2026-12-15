//! A payment plan as an R4 `Contract` (`DESIGN.md` §1.10): one per plan,
//! built by a producer with [`Plan::contract`] and read by a store with
//! [`Plan::read`].
//!
//! A plan is a promise of payments and is in no balance and no payment total.
//! Money that was paid is a `PaymentReconciliation`, which a paid installment
//! may name.

use serde_json::{json, Map, Number, Value};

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

/// One installment the source gives.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Installment {
    /// Its number in the plan, only where the source prints one.
    pub number: Option<u32>,
    /// `next` and `last` both, on one installment, when it is both.
    pub roles: Vec<Role>,
    pub state: Option<InstallmentState>,
    pub amount: Option<Number>,
    /// `YYYY-MM-DD` as the source states it. Never worked out.
    pub date: Option<String>,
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
        if let Some(n) = self.number {
            v.insert("identifier".into(), json!({"value": n.to_string()}));
        }
        if let Some(amount) = &self.amount {
            v.insert("net".into(), money(amount.clone()));
        }
        if let Some(date) = &self.date {
            v.insert("paymentDate".into(), date.clone().into());
        }
        Some(Value::Object(v))
    }

    fn read(v: &Value) -> Option<Installment> {
        let concept = &v["entityCodeableConcept"];
        let read = Installment {
            number: v["identifier"]["value"]
                .as_str()
                .and_then(|n| n.parse().ok()),
            roles: list(&concept["coding"])
                .filter(|c| c["system"] == INSTALLMENT_ROLE_SYSTEM)
                .filter_map(|c| c["code"].as_str().and_then(Role::from_code))
                .collect(),
            state: code_in(concept, INSTALLMENT_STATE_SYSTEM).and_then(InstallmentState::from_code),
            amount: amount(&v["net"]),
            date: text(&v["paymentDate"]),
            payment: extension(v, INSTALLMENT_PAYMENT)
                .and_then(|e| text(&e["valueReference"]["reference"])),
        };
        (read != Installment::default()).then_some(read)
    }
}

/// A payment plan. Each figure is the source's own, and `None` where it gives
/// none: no producer works one out.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The resource id, the same in every statement that shows the plan.
    pub id: String,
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
    pub first_date: Option<String>,
    pub last_date: Option<String>,
    pub frequency: Option<Frequency>,
    /// The frequency in the source's words.
    pub frequency_text: Option<String>,
    /// Whether the site charges each installment by itself.
    pub automatic: bool,
    /// Whether a card pays it.
    pub by_card: bool,
    /// The card's last four digits.
    pub card_last4: Option<String>,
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
    pub fn new(id: impl Into<String>, patient: impl Into<String>) -> Plan {
        Plan {
            id: id.into(),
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
            by_card: false,
            card_last4: None,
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
        v.insert("id".into(), self.id.clone().into());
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
                applies.insert(key.into(), date.clone().into());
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
        let card = self.by_card || self.card_last4.is_some();
        let methods: Vec<Value> = [("automatic", self.automatic), ("card", card)]
            .into_iter()
            .filter(|(_, said)| *said)
            .map(|(code, _)| concept(PLAN_METHOD_SYSTEM, code))
            .collect();
        if !methods.is_empty() {
            let mut context = Map::new();
            context.insert("code".into(), methods.into());
            if let Some(last4) = &self.card_last4 {
                context.insert("text".into(), last4.clone().into());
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
        let mut plan = Plan::new(contract["id"].as_str()?, patient);
        plan.status = contract["status"].as_str().and_then(PlanStatus::from_code);
        plan.number = list(&contract["identifier"])
            .find_map(|i| Some((text(&i["system"])?, text(&i["value"])?)));
        plan.provider = text(&contract["author"]["reference"]);
        for term in list(&contract["term"]) {
            plan.first_date = plan.first_date.or_else(|| text(&term["applies"]["start"]));
            plan.last_date = plan.last_date.or_else(|| text(&term["applies"]["end"]));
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
                        self.by_card = true;
                        self.card_last4 = text(&context["text"]);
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

    fn installment(state: InstallmentState, amount: &str, date: Option<&str>) -> Installment {
        Installment {
            state: Some(state),
            amount: number(amount),
            date: date.map(str::to_string),
            ..Installment::default()
        }
    }

    fn plan() -> Plan {
        use InstallmentState::{Missed, Paid, Scheduled};
        let mut paid = installment(Paid, "8.25", Some("2020-01-08"));
        paid.number = Some(1);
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
            first_date: Some("2020-01-08".into()),
            last_date: Some("2020-03-04".into()),
            frequency: Some(Frequency::Biweekly),
            frequency_text: Some("Every 2 weeks".into()),
            automatic: true,
            by_card: true,
            card_last4: Some("0000".into()),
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
            ..Plan::new("plan-0000-1", "Patient/example")
        }
    }

    #[test]
    fn a_plan_is_the_contract_of_the_fixture_and_reads_back() {
        assert_eq!(plan().contract(), fixture());
        assert_eq!(Plan::read(&fixture()), Some(plan()));
    }

    #[test]
    fn what_the_source_does_not_give_is_not_there() {
        let mut bare = Plan::new("plan-1", "Patient/example");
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
        let mut plan = Plan::new("plan-1", "Patient/example");
        plan.site_status = Some("Pending".into());
        let v = plan.contract();
        assert!(v.get("status").is_none());
        assert_eq!(Plan::read(&v), Some(plan));
    }

    #[test]
    fn the_next_installment_that_is_the_last_is_one_item() {
        let mut plan = Plan::new("plan-1", "Patient/example");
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
