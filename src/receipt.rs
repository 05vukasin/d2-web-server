//! The text receipt a runner downloads after registering.
//!
//! This is the one place in the backend that contains Serbian text: the receipt is a
//! document for the runner, so it is written in the language of the user interface.

use crate::date;
use crate::model::{Race, Registration};

fn race_name(race: Race) -> &'static str {
    match race {
        Race::Half => "Polumaraton (21 km)",
        Race::Ten => "Trka na 10 km",
        Race::Full => "Maraton (42 km)",
    }
}

/// `token` is the cancellation code. It is printed only for the owner of the registration.
pub fn text(reg: &Registration, token: Option<&str>) -> String {
    let mut s = format!(
        "MARATON 2027 - POTVRDA PRIJAVE\n\
         ==============================\n\
         Startni broj:        {}\n\
         Ime:                 {}\n\
         Prezime:             {}\n\
         JMBG:                {}\n\
         E-mail:              {}\n\
         Trka:                {}\n\
         Start:               {}\n\
         Veličina majice:     {}\n\
         Startni paket:       {}\n\
         Datum prijave:       {}\n\
         Startnina:           {}\n\
         Referenca za kasu:   {}\n",
        reg.num,
        reg.first,
        reg.last,
        reg.jmbg,
        reg.email,
        race_name(reg.race),
        date::format(reg.race.start()),
        reg.shirt.as_str(),
        if reg.vip { "VIP" } else { "običan" },
        date::format(reg.created),
        if reg.pays_fee() { "plaća se (18-70 godina na dan trke)" } else { "ne plaća se" },
        reg.pay_ref,
    );
    if let Some(t) = token {
        s.push_str(&format!("Kod za otkazivanje:  {}\n", t));
    }
    s
}
