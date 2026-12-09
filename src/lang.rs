use serde::Serialize;

/// The package texts of one locale (the PHP package's `lang/` files).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Messages {
    pub subscribed: &'static str,
    pub subscribe_title: &'static str,
    pub subscribe_email_label: &'static str,
    pub subscribe_button: &'static str,
    pub confirm_subject: &'static str,
    pub confirm_heading: &'static str,
    pub confirm_body: &'static str,
    pub confirm_button: &'static str,
    pub confirmed_title: &'static str,
    pub confirmed_body: &'static str,
    pub unsubscribed_title: &'static str,
    pub unsubscribed_body: &'static str,
    pub unsubscribe: &'static str,
    pub status_draft: &'static str,
    pub status_scheduled: &'static str,
    pub status_sending: &'static str,
    pub status_sent: &'static str,
    pub recipient_sent: &'static str,
    pub recipient_failed: &'static str,
    pub content_rich_text: &'static str,
    pub content_markdown: &'static str,
    pub content_html: &'static str,
}

const EN: Messages = Messages {
    subscribed: "Thank you! Please check your inbox to confirm your subscription.",
    subscribe_title: "Subscribe to our newsletter",
    subscribe_email_label: "Email address",
    subscribe_button: "Subscribe",
    confirm_subject: "Confirm your subscription",
    confirm_heading: "Confirm your subscription",
    confirm_body: "Please confirm that you would like to receive emails from us by clicking the button below.",
    confirm_button: "Confirm Subscription",
    confirmed_title: "Subscription Confirmed",
    confirmed_body: "Your subscription has been confirmed. Thank you!",
    unsubscribed_title: "Unsubscribed",
    unsubscribed_body: "You have been unsubscribed and will no longer receive emails from this list.",
    unsubscribe: "Unsubscribe",
    status_draft: "Draft",
    status_scheduled: "Scheduled",
    status_sending: "Sending",
    status_sent: "Sent",
    recipient_sent: "Sent",
    recipient_failed: "Failed",
    content_rich_text: "Rich Text",
    content_markdown: "Markdown",
    content_html: "HTML",
};

const PT_BR: Messages = Messages {
    subscribed: "Obrigado! Verifique sua caixa de entrada para confirmar sua inscrição.",
    subscribe_title: "Inscreva-se em nossa newsletter",
    subscribe_email_label: "Endereço de e-mail",
    subscribe_button: "Inscrever-se",
    confirm_subject: "Confirme sua inscrição",
    confirm_heading: "Confirme sua inscrição",
    confirm_body: "Confirme que deseja receber nossos e-mails clicando no botão abaixo.",
    confirm_button: "Confirmar Inscrição",
    confirmed_title: "Inscrição Confirmada",
    confirmed_body: "Sua inscrição foi confirmada. Obrigado!",
    unsubscribed_title: "Inscrição Cancelada",
    unsubscribed_body: "Você foi removido desta lista e não receberá mais nossos e-mails.",
    unsubscribe: "Cancelar inscrição",
    status_draft: "Rascunho",
    status_scheduled: "Agendada",
    status_sending: "Enviando",
    status_sent: "Enviada",
    recipient_sent: "Enviado",
    recipient_failed: "Falhou",
    content_rich_text: "Texto Rico",
    content_markdown: "Markdown",
    content_html: "HTML",
};

/// The bundled locales.
pub static LOCALES: &[(&str, Messages)] = &[("en", EN), ("pt_BR", PT_BR)];

/// The texts of `locale` (`pt-BR`, `pt_BR` and `pt_br` alike), falling back to `en`.
#[must_use]
pub fn translate(locale: &str) -> &'static Messages {
    let locale = locale.replace('-', "_");
    LOCALES
        .iter()
        .find(|(code, _)| code.eq_ignore_ascii_case(&locale))
        .map_or(&EN, |(_, m)| m)
}

#[cfg(test)]
mod tests {
    use super::translate;

    #[test]
    fn falls_back_to_en() {
        assert_eq!(translate("pt-BR").unsubscribe, "Cancelar inscrição");
        assert_eq!(translate("pt_br").subscribe_button, "Inscrever-se");
        assert_eq!(translate("fr").unsubscribe, "Unsubscribe");
    }
}
