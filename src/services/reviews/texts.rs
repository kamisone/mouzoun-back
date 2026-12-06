//! Fixed wording of the code-built parts of review emails (stars, footer, Google card, rejection
//! reasons). Template bodies are edited in Admin › E-mails. Languages without an entry use English;
//! German and Spanish wording is to be reviewed by a native speaker (back/docs/i18n/README.md).

use chrono::NaiveDate;

use crate::db::reviews::RejectionReason;
use crate::services::email::format;

fn base(locale: &str) -> &str {
    locale.split(['-', '_']).next().unwrap_or(locale)
}

/// "du 3 au 5 mars 2026" / "le 3 mars 2026": when the guest was here.
pub fn experience_label(from: Option<NaiveDate>, to: Option<NaiveDate>, locale: &str) -> String {
    let d = |day: NaiveDate| format::date(day, locale);
    match (from, to) {
        (Some(a), Some(b)) if a != b => match base(locale) {
            "fr" => format!("du {} au {}", d(a), d(b)),
            "ar" => format!("من {} إلى {}", d(a), d(b)),
            "es" => format!("del {} al {}", d(a), d(b)),
            "de" => format!("vom {} bis {}", d(a), d(b)),
            _ => format!("from {} to {}", d(a), d(b)),
        },
        (Some(a), _) | (None, Some(a)) => match base(locale) {
            "fr" => format!("le {}", d(a)),
            "ar" => format!("يوم {}", d(a)),
            "es" => format!("el {}", d(a)),
            "de" => format!("am {}", d(a)),
            _ => format!("on {}", d(a)),
        },
        (None, None) => String::new(),
    }
}

/// Text equivalent of one email star ("4 étoiles sur 5").
/// "mars 2027", "März 2027", "marzo de 2027".
pub fn month_year(d: NaiveDate, locale: &str) -> String {
    use chrono::Datelike;
    let m = format::month_name(d.month(), locale);
    match base(locale) {
        "es" => format!("{m} de {}", d.year()),
        _ => format!("{m} {}", d.year()),
    }
}

/// Default alt text of a guest photo: "Photo de Camille D., mars 2027" (the moderator can change it).
pub fn photo_alt(name: &str, date: Option<NaiveDate>, locale: &str, index: usize) -> String {
    let when = date.map(|d| month_year(d, locale));
    let n = index + 1;
    match (locale, when) {
        ("fr", Some(w)) => format!("Photo {n} de {name}, {w}"),
        ("fr", None) => format!("Photo {n} de {name}"),
        ("ar", Some(w)) => format!("الصورة {n} من {name}، {w}"),
        ("ar", None) => format!("الصورة {n} من {name}"),
        ("es", Some(w)) => format!("Foto {n} de {name}, {w}"),
        ("es", None) => format!("Foto {n} de {name}"),
        ("de", Some(w)) => format!("Foto {n} von {name}, {w}"),
        ("de", None) => format!("Foto {n} von {name}"),
        (_, Some(w)) => format!("Photo {n} by {name}, {w}"),
        (_, None) => format!("Photo {n} by {name}"),
    }
}

pub fn star_label(n: u8, locale: &str) -> String {
    match (base(locale), n) {
        ("fr", 1) => "1 étoile sur 5".into(),
        ("fr", _) => format!("{n} étoiles sur 5"),
        ("ar", _) => format!("{n} من 5 نجوم"),
        ("es", 1) => "1 estrella de 5".into(),
        ("es", _) => format!("{n} estrellas de 5"),
        ("de", 1) => "1 von 5 Sternen".into(),
        ("de", _) => format!("{n} von 5 Sternen"),
        (_, 1) => "1 star out of 5".into(),
        _ => format!("{n} stars out of 5"),
    }
}

pub struct EmailTexts {
    pub stars_hint: &'static str,
    pub footer_note: &'static str,
    pub policy_label: &'static str,
    pub unsubscribe_label: &'static str,
    pub google_title: &'static str,
    pub google_text: &'static str,
    pub google_button: &'static str,
}

pub fn email_texts(locale: &str) -> EmailTexts {
    match base(locale) {
        "fr" => EmailTexts {
            stars_hint: "Touchez une étoile pour commencer",
            footer_note: "Vous recevez cet e-mail une seule fois après votre séjour, avec au plus un rappel. Tous nos voyageurs reçoivent la même demande ; aucun avis n'est récompensé.",
            policy_label: "Comment nous recueillons les avis",
            unsubscribe_label: "Ne plus recevoir de demande d'avis",
            google_title: "Vous pouvez aussi partager votre expérience sur Google",
            google_text: "Si vous le souhaitez, votre avis aide aussi les voyageurs qui nous cherchent sur Google Maps.",
            google_button: "Écrire un avis Google",
        },
        "ar" => EmailTexts {
            stars_hint: "اضغط على نجمة للبدء",
            footer_note: "تصلك هذه الرسالة مرة واحدة بعد إقامتك، مع تذكير واحد على الأكثر. يتلقى جميع ضيوفنا الطلب نفسه، ولا نقدّم أي مكافأة مقابل الآراء.",
            policy_label: "كيف نجمع الآراء",
            unsubscribe_label: "عدم تلقي طلبات التقييم بعد الآن",
            google_title: "يمكنك أيضًا مشاركة تجربتك على Google",
            google_text: "إن رغبت في ذلك، يساعد رأيك أيضًا المسافرين الذين يبحثون عنا على خرائط Google.",
            google_button: "كتابة تقييم على Google",
        },
        "es" => EmailTexts {
            stars_hint: "Toca una estrella para empezar",
            footer_note: "Recibes este correo una sola vez después de tu estancia, con un recordatorio como máximo. Todos nuestros viajeros reciben la misma petición; ninguna opinión se recompensa.",
            policy_label: "Cómo recogemos las opiniones",
            unsubscribe_label: "No recibir más peticiones de opinión",
            google_title: "También puedes compartir tu experiencia en Google",
            google_text: "Si quieres, tu opinión también ayuda a los viajeros que nos buscan en Google Maps.",
            google_button: "Escribir una opinión en Google",
        },
        "de" => EmailTexts {
            stars_hint: "Tippen Sie auf einen Stern, um zu beginnen",
            footer_note: "Sie erhalten diese E-Mail einmal nach Ihrem Aufenthalt, mit höchstens einer Erinnerung. Alle Gäste erhalten dieselbe Anfrage; Bewertungen werden nicht belohnt.",
            policy_label: "Wie wir Bewertungen sammeln",
            unsubscribe_label: "Keine Bewertungsanfragen mehr erhalten",
            google_title: "Sie können Ihre Erfahrung auch auf Google teilen",
            google_text: "Wenn Sie möchten, hilft Ihre Bewertung auch Reisenden, die uns auf Google Maps suchen.",
            google_button: "Google-Bewertung schreiben",
        },
        _ => EmailTexts {
            stars_hint: "Tap a star to start",
            footer_note: "You receive this email once after your stay, with at most one reminder. Every guest gets the same request; no review is rewarded.",
            policy_label: "How we collect reviews",
            unsubscribe_label: "Stop review requests",
            google_title: "You can also share your experience on Google",
            google_text: "If you like, your review also helps travellers who look for us on Google Maps.",
            google_button: "Write a Google review",
        },
    }
}

/// Why a review was not published, in the author's language (`review_rejected`).
pub fn reason_label(reason: RejectionReason, locale: &str) -> &'static str {
    use RejectionReason::*;
    match (base(locale), reason) {
        ("fr", Insult) => "propos injurieux ou discriminatoires",
        ("fr", PersonalData) => "données personnelles (nom complet, téléphone, adresse e-mail…)",
        ("fr", OffTopic) => "contenu sans rapport avec le séjour",
        ("fr", Spam) => "contenu publicitaire ou répété",
        ("fr", ConflictOfInterest) => "conflit d'intérêts",
        ("fr", NotGenuine) => "l'avis ne correspond pas à une expérience vécue",
        ("fr", Duplicate) => "avis déjà publié",
        ("fr", Other) => "non-respect de notre politique de publication",
        ("ar", Insult) => "عبارات مسيئة أو تمييزية",
        ("ar", PersonalData) => "بيانات شخصية (الاسم الكامل، الهاتف، البريد الإلكتروني…)",
        ("ar", OffTopic) => "محتوى لا علاقة له بالإقامة",
        ("ar", Spam) => "محتوى إعلاني أو مكرر",
        ("ar", ConflictOfInterest) => "تضارب في المصالح",
        ("ar", NotGenuine) => "الرأي لا يتعلق بتجربة فعلية",
        ("ar", Duplicate) => "رأي منشور مسبقًا",
        ("ar", Other) => "عدم احترام سياسة النشر لدينا",
        ("es", Insult) => "comentarios insultantes o discriminatorios",
        ("es", PersonalData) => "datos personales (nombre completo, teléfono, correo…)",
        ("es", OffTopic) => "contenido sin relación con la estancia",
        ("es", Spam) => "contenido publicitario o repetido",
        ("es", ConflictOfInterest) => "conflicto de intereses",
        ("es", NotGenuine) => "la opinión no corresponde a una experiencia vivida",
        ("es", Duplicate) => "opinión ya publicada",
        ("es", Other) => "incumplimiento de nuestra política de publicación",
        ("de", Insult) => "beleidigende oder diskriminierende Äußerungen",
        ("de", PersonalData) => "personenbezogene Daten (vollständiger Name, Telefon, E-Mail…)",
        ("de", OffTopic) => "Inhalt ohne Bezug zum Aufenthalt",
        ("de", Spam) => "Werbung oder wiederholter Inhalt",
        ("de", ConflictOfInterest) => "Interessenkonflikt",
        ("de", NotGenuine) => "die Bewertung beruht nicht auf einem tatsächlichen Erlebnis",
        ("de", Duplicate) => "bereits veröffentlichte Bewertung",
        ("de", Other) => "Verstoß gegen unsere Veröffentlichungsrichtlinien",
        (_, Insult) => "insulting or discriminatory remarks",
        (_, PersonalData) => "personal data (full name, phone number, email address…)",
        (_, OffTopic) => "content unrelated to the stay",
        (_, Spam) => "advertising or repeated content",
        (_, ConflictOfInterest) => "conflict of interest",
        (_, NotGenuine) => "the review does not describe a real experience",
        (_, Duplicate) => "review already published",
        (_, Other) => "it does not follow our publication policy",
    }
}

/// The public name of an anonymised author (erasure), in the review's language.
pub fn anonymous_name(locale: &str) -> &'static str {
    match base(locale) {
        "fr" => "Voyageur",
        "ar" => "مسافر",
        "es" => "Viajero",
        "de" => "Reisender",
        _ => "Traveller",
    }
}

/// The note to the author prefilled in the reject dialog, per reason, in the author's language
/// (staff may edit it before sending).
pub fn rejection_note(reason: RejectionReason, locale: &str) -> &'static str {
    use RejectionReason::*;
    match (base(locale), reason) {
        ("fr", Insult) => {
            "Votre avis contient des propos que nous ne pouvons pas publier. Vous pouvez nous écrire un nouvel avis, critique ou non, sans ces termes."
        }
        ("fr", PersonalData) => {
            "Votre avis contient des données personnelles (nom complet, téléphone ou adresse e-mail). Utilisez le lien ci-dessous pour les retirer : votre avis sera ensuite relu."
        }
        ("fr", OffTopic) => {
            "Votre avis ne parle pas de votre séjour ou de votre expérience chez nous. Nous ne publions que des avis sur une expérience vécue."
        }
        ("fr", Spam) => {
            "Votre avis contient de la publicité ou un contenu répété. Nous ne pouvons pas le publier."
        }
        ("fr", ConflictOfInterest) => {
            "Nous ne publions pas les avis rédigés par des personnes liées au camp (équipe, proches, partenaires)."
        }
        ("fr", NotGenuine) => {
            "Nous n'avons pas pu rattacher votre avis à un séjour ou une commande chez nous."
        }
        ("fr", Duplicate) => {
            "Vous avez déjà publié un avis sur cette expérience : nous gardons le premier."
        }
        ("fr", Other) => "Votre avis ne respecte pas notre politique de publication.",
        ("en", Insult) => {
            "Your review contains language we cannot publish. You are welcome to write a new review, critical or not, without these words."
        }
        ("en", PersonalData) => {
            "Your review contains personal data (a full name, phone number or email address). Use the link below to remove it: your review will then be checked again."
        }
        ("en", OffTopic) => {
            "Your review does not describe your stay or experience with us. We only publish reviews of a real experience."
        }
        ("en", Spam) => {
            "Your review contains advertising or repeated content, so we cannot publish it."
        }
        ("en", ConflictOfInterest) => {
            "We do not publish reviews written by people linked to the camp (staff, relatives, partners)."
        }
        ("en", NotGenuine) => "We could not match your review to a stay or an order with us.",
        ("en", Duplicate) => {
            "You have already published a review of this experience: we keep the first one."
        }
        ("en", Other) => "Your review does not follow our publication policy.",
        ("ar", Insult) => {
            "يحتوي رأيك على عبارات لا يمكننا نشرها. يمكنك كتابة رأي جديد، ناقدًا كان أم لا، من دون هذه العبارات."
        }
        ("ar", PersonalData) => {
            "يحتوي رأيك على بيانات شخصية (اسم كامل أو رقم هاتف أو بريد إلكتروني). استخدم الرابط أدناه لحذفها، ثم سنراجع رأيك من جديد."
        }
        ("ar", OffTopic) => {
            "لا يتحدث رأيك عن إقامتك أو تجربتك لدينا. ننشر فقط الآراء المتعلقة بتجربة فعلية."
        }
        ("ar", Spam) => "يحتوي رأيك على محتوى إعلاني أو مكرر، لذا لا يمكننا نشره.",
        ("ar", ConflictOfInterest) => {
            "لا ننشر الآراء التي يكتبها أشخاص مرتبطون بالمخيم (الفريق أو الأقارب أو الشركاء)."
        }
        ("ar", NotGenuine) => "لم نتمكن من ربط رأيك بإقامة أو طلب لدينا.",
        ("ar", Duplicate) => "سبق أن نشرت رأيًا حول هذه التجربة، ونحتفظ بالرأي الأول.",
        ("ar", Other) => "لا يحترم رأيك سياسة النشر لدينا.",
        ("es", Insult) => {
            "Tu opinión contiene expresiones que no podemos publicar. Puedes escribir una nueva opinión, crítica o no, sin esas palabras."
        }
        ("es", PersonalData) => {
            "Tu opinión contiene datos personales (nombre completo, teléfono o correo electrónico). Usa el enlace de abajo para quitarlos: después volveremos a revisarla."
        }
        ("es", OffTopic) => {
            "Tu opinión no habla de tu estancia o de tu experiencia con nosotros. Solo publicamos opiniones sobre una experiencia vivida."
        }
        ("es", Spam) => {
            "Tu opinión contiene publicidad o contenido repetido, por lo que no podemos publicarla."
        }
        ("es", ConflictOfInterest) => {
            "No publicamos opiniones escritas por personas vinculadas al campamento (equipo, familiares, socios)."
        }
        ("es", NotGenuine) => {
            "No hemos podido relacionar tu opinión con una estancia o un pedido con nosotros."
        }
        ("es", Duplicate) => {
            "Ya publicaste una opinión sobre esta experiencia: conservamos la primera."
        }
        ("es", Other) => "Tu opinión no respeta nuestra política de publicación.",
        ("de", Insult) => {
            "Ihre Bewertung enthält Äußerungen, die wir nicht veröffentlichen können. Gerne können Sie eine neue Bewertung schreiben, kritisch oder nicht, ohne diese Ausdrücke."
        }
        ("de", PersonalData) => {
            "Ihre Bewertung enthält personenbezogene Daten (vollständiger Name, Telefonnummer oder E-Mail-Adresse). Über den Link unten können Sie sie entfernen; danach prüfen wir Ihre Bewertung erneut."
        }
        ("de", OffTopic) => {
            "Ihre Bewertung beschreibt nicht Ihren Aufenthalt oder Ihr Erlebnis bei uns. Wir veröffentlichen nur Bewertungen tatsächlicher Erlebnisse."
        }
        ("de", Spam) => {
            "Ihre Bewertung enthält Werbung oder wiederholte Inhalte, daher können wir sie nicht veröffentlichen."
        }
        ("de", ConflictOfInterest) => {
            "Wir veröffentlichen keine Bewertungen von Personen, die mit dem Camp verbunden sind (Team, Angehörige, Partner)."
        }
        ("de", NotGenuine) => {
            "Wir konnten Ihre Bewertung keinem Aufenthalt und keiner Bestellung bei uns zuordnen."
        }
        ("de", Duplicate) => {
            "Sie haben dieses Erlebnis bereits bewertet: Wir behalten die erste Bewertung."
        }
        ("de", Other) => "Ihre Bewertung entspricht nicht unseren Veröffentlichungsrichtlinien.",
        (_, r) => rejection_note(r, "en"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_has_all_rejection_reasons() {
        for locale in ["fr", "en", "ar", "es", "de"] {
            for r in RejectionReason::ALL {
                assert!(!reason_label(*r, locale).is_empty());
                assert!(!rejection_note(*r, locale).is_empty());
            }
        }
        assert_eq!(star_label(1, "fr"), "1 étoile sur 5");
        assert_eq!(star_label(4, "en"), "4 stars out of 5");
    }
}
