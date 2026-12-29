diesel::table! {
    accounts (id) {
        id -> BigInt,
        email -> Text,
        tag -> Nullable<Text>,
        device_id -> Nullable<Text>,
        access_token -> Text,
        refresh_token -> Nullable<Text>,
        obtained_at -> Nullable<Text>,
        user_json -> Nullable<Text>,
        available -> Integer,
        use_status -> Text,
        proxy -> Text,
        proxy_fallback_direct -> Integer,
        unavailable_reason -> Nullable<Text>,
        has_pro_features -> Nullable<Integer>,
        tier -> Nullable<Text>,
        sub_status -> Nullable<Text>,
        trial_days_left -> Nullable<BigInt>,
        current_period_end -> Nullable<BigInt>,
        trial_requests_per_hour -> Nullable<Double>,
        remaining_credits -> Nullable<Double>,
        total_credits -> Nullable<Double>,
        remaining_usd -> Nullable<Double>,
        next_credits_at -> Nullable<Text>,
        info_fetched_at -> Nullable<Text>,
        cooldown_until -> Nullable<BigInt>,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    filter_rules (id) {
        id -> BigInt,
        name -> Text,
        match_text -> Text,
        replace_text -> Text,
        match_mode -> Text,
        scopes -> Text,
        enabled -> Bool,
        sort_order -> BigInt,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}

diesel::table! {
    model_aliases (alias) {
        alias -> Text,
        model_id -> Text,
        created_at -> BigInt,
    }
}

diesel::table! {
    request_logs (id) {
        id -> BigInt,
        request_id -> Text,
        created_at -> BigInt,
        method -> Nullable<Text>,
        path -> Nullable<Text>,
        model -> Nullable<Text>,
        upstream_model -> Nullable<Text>,
        effort -> Nullable<Text>,
        inbound_headers -> Nullable<Text>,
        inbound_json -> Nullable<Text>,
        upstream_headers -> Nullable<Text>,
        upstream_json -> Nullable<Text>,
        filter_hits -> Nullable<Text>,
        response_headers -> Nullable<Text>,
        response_text -> Nullable<Text>,
    }
}

diesel::table! {
    statistics (id) {
        id -> Text,
        request_id -> Text,
        api_key -> Nullable<Text>,
        api_key_masked -> Nullable<Text>,
        requested_at -> BigInt,
        started_at -> BigInt,
        finished_at -> Nullable<BigInt>,
        request_ip -> Nullable<Text>,
        account_email -> Text,
        requested_model -> Text,
        upstream_provider -> Text,
        upstream_model -> Text,
        requested_effort -> Nullable<Text>,
        requested_thinking_json -> Nullable<Text>,
        upstream_effort -> Nullable<Text>,
        call_type -> Text,
        status -> Text,
        http_status -> Nullable<Integer>,
        error_message -> Nullable<Text>,
        usage_json -> Nullable<Text>,
        upstream_locale -> Nullable<Text>,
        upstream_timezone -> Nullable<Text>,
        client_session -> Nullable<Text>,
    }
}

diesel::table! {
    vision_logs (id) {
        id -> BigInt,
        request_id -> Text,
        created_at -> BigInt,
        account_email -> Text,
        requested_model -> Nullable<Text>,
        upstream_model -> Nullable<Text>,
        kind -> Text,
        arguments -> Nullable<Text>,
        media_type -> Text,
        image_path -> Text,
        image_size -> BigInt,
        content_hash -> Text,
        cache_hit -> Bool,
        answer_preview -> Nullable<Text>,
        upstream_url -> Nullable<Text>,
    }
}

diesel::allow_tables_to_appear_in_same_query!(accounts, model_aliases, request_logs, statistics);

diesel::table! {
    api_keys (id) {
        id -> Text,
        api_key -> Text,
        name -> Nullable<Text>,
        enabled -> Bool,
        concurrency_limit -> BigInt,
        starts_at -> Nullable<BigInt>,
        ends_at -> Nullable<BigInt>,
        quota_kind -> Text,
        quota_limit -> Nullable<BigInt>,
        used_credits -> BigInt,
        used_cost -> BigInt,
        model_ids -> Nullable<Text>,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}
