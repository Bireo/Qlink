// Included inside `mod win_impl` of `window.rs`.
// Single-layer mutually exclusive popup renderer:
//   - ControlHub(HubTab) (Unified fixed 408x508 glass window across ALL 7 tabs — ZERO size/button jump!)
//   - QuickCapsule (Floating Ball compact quick-action capsule with permanent 面板 & 退出)
//   - ContextMenu (Right-click quick mode & alignment switcher)

pub(super) fn quick_capsule_item_disabled(item: ToolbarItemId, vdd_status: &str) -> bool {
    matches!(item, ToolbarItemId::VddExtend | ToolbarItemId::VddSolo) && !is_vdd_available(vdd_status)
}

#[allow(clippy::too_many_arguments)]
unsafe fn paint_active_popup(
    factory: &ID2D1Factory,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    st_ref: Option<&ID2D1StrokeStyle>,
    fonts: &D2dFonts,
    state: &SharedState,
    ov: &mut OverlayInteract,
    ui: &ViewerUiState,
    wp_thumbs: &[Option<ID2D1Bitmap>],
    visible_items: &[ToolbarItemId],
    cw: f32,
    ch: f32,
    s: f32,
    is_fs: bool,
    nv12_shader: bool,
    dxgi_zc: bool,
    live_w: u32,
    live_h: u32,
    pop_raw: f32,
    pop_a: f32,
    topbar_bottom: f32,
    pending_shimmer: Option<(UiHitId, f32)>,
) {
    let popup = ov.render_popup;
    if popup == ActivePopup::None || pop_a <= 0.01 {
        ov.max_scroll = 0.0;
        ov.scroll_viewport = d2d_rect(0.0, 0.0, 0.0, 0.0);
        return;
    }

    let margin = 12.0 * s;
    let mode_now = ov.cfg.mode;
    let side_edge = ov.cfg.side_edge;
    let hovered_now = ov.hovered;
    let is_open_logical = ov.active_popup != ActivePopup::None;
    let annotate_on = state.annotate_mode.load(Ordering::Acquire);
    let mouse_locked_now = state.mouse_locked.load(Ordering::Acquire);
    let vsync_on = state.vsync_enabled.load(Ordering::Acquire);
    let scale_fill_now = ov.scale_fill;
    let pinned_now = ov.cfg.pinned;

    let now_for_confirm = Instant::now();
    let pending_power = ov
        .pending_power_confirm
        .and_then(|(pid, exp)| if now_for_confirm < exp { Some(pid) } else { None });
    if pending_power.is_none() {
        ov.pending_power_confirm = None;
    }

    // Pre-sample animated liquid switch springs cleanly
    let sw_vsync = ov.switch_progress(1, vsync_on);
    let sw_relay = ov.switch_progress(2, ui.relay_assist);
    let sw_net_hud = ov.switch_progress(3, ui.show_net_hud);
    let sw_clip = ov.switch_progress(4, ui.clipboard_enabled);
    let sw_fs = ov.switch_progress(5, is_fs);
    let sw_scale_fill = ov.switch_progress(6, scale_fill_now);
    let sw_lock_disc = ov.switch_progress(7, ui.lock_on_disconnect);
    let sw_auto_unlock = ov.switch_progress(8, ui.auto_unlock_enabled);
    let sw_host_mute = ov.switch_progress(9, ui.host_muted);
    let sw_privacy = ov.switch_progress(10, ui.privacy_active);
    let sw_view_only = ov.switch_progress(11, ui.view_only);
    let sw_mic = ov.switch_progress(12, ui.mic_active);
    let sw_mouse_lock = ov.switch_progress(13, mouse_locked_now);
    let sw_annotate = ov.switch_progress(14, annotate_on);
    let sw_autohide = ov.switch_progress(15, !pinned_now);

    let sw_w = 38.0 * s;
    let sw_h = 21.0 * s;
    let switch_rect = |right_edge: f32, row_top: f32, row_h: f32| -> D2D_RECT_F {
        let r = right_edge - 12.0 * s;
        let t = row_top + (row_h - sw_h) * 0.5;
        d2d_rect(r - sw_w, t, r, t + sw_h)
    };
    let draw_active_pill = |rc: D2D_RECT_F, radius: f32, a: f32| {
        fill_rrect(rt, brush, rc, radius, rgba(10, 132, 255, 0.92 * a));
        let inset = (radius * 0.68).min((rc.right - rc.left) * 0.25);
        if rc.right - rc.left > inset * 2.0 + 4.0 * s {
            brush.SetColor(&rgba(175, 224, 255, 0.42 * a));
            rt.DrawLine(
                d2d_pt(rc.left + inset, rc.top + 0.9 * s),
                d2d_pt(rc.right - inset, rc.top + 0.9 * s),
                brush,
                0.8 * s,
                None,
            );
        }
    };

    // Rock-steady deterministic anchor: NEVER shifts when switching tabs or toggling toolbar items!
    let anchor_unified = |pw: f32, ph: f32| -> (D2D_RECT_F, f32, f32) {
        let bloom = (1.0 - pop_raw) * 10.0 * s;
        match mode_now {
            BarMode::TopBar => {
                let l = match ov.cfg.topbar_align {
                    TopBarAlign::Left => 14.0 * s,
                    TopBarAlign::Right => (cw - pw - 14.0 * s).max(margin),
                    TopBarAlign::Center => ((cw - pw) * 0.5).max(margin),
                    TopBarAlign::Custom => (ov.cfg.custom_x_ratio * cw - pw * 0.5)
                        .clamp(margin, (cw - pw - margin).max(margin)),
                };
                let bar_y_fixed = match ov.cfg.topbar_align {
                    TopBarAlign::Custom => (ov.cfg.custom_y_ratio * ch).clamp(8.0 * s, (ch - 48.0 * s).max(8.0 * s)),
                    _ => 8.0 * s,
                };
                let below_t = bar_y_fixed + 38.0 * s + 8.0 * s;
                let flip_up = below_t + ph + margin > ch && bar_y_fixed - ph - 8.0 * s >= margin;
                let t = if flip_up {
                    (bar_y_fixed - ph - 8.0 * s).clamp(margin, (ch - ph - margin).max(margin))
                } else {
                    below_t.clamp(margin, (ch - ph - margin).max(margin))
                };
                let dy = if flip_up { bloom } else { -bloom };
                (d2d_rect(l, t, l + pw, t + ph), 0.0, dy)
            }
            BarMode::SideRail | BarMode::FloatingBall => {
                let (l, dx) = match side_edge {
                    SideEdge::Left => (62.0 * s, -bloom),
                    SideEdge::Right => ((cw - pw - 62.0 * s).max(margin), bloom),
                };
                let t = ((ch - ph) * 0.5).clamp(margin, (ch - ph - margin).max(margin));
                (d2d_rect(l, t, l + pw, t + ph), dx, 0.0)
            }
        }
    };

    let card_hov = rgba(255, 255, 255, 0.105 * pop_a);
    let div_col = rgba(255, 255, 255, 0.075 * pop_a);
    let txt_pri = rgba(244, 247, 252, 0.96 * pop_a);
    let txt_sec = rgba(156, 165, 182, 0.92 * pop_a);
    let accent = rgba(10, 132, 255, pop_a);
    let active_bg = rgba(10, 132, 255, 0.22 * pop_a);

    let mut next_scroll_vp = d2d_rect(0.0, 0.0, 0.0, 0.0);
    let mut next_max_scroll = 0.0f32;
    let cur_scroll_y = ov.scroll_y;
    let tab_ind_val = ov.tab_indicator.value;
    let tab_fade_val = ov.tab_fade.value.clamp(0.0, 1.0);
    let security_wp_open = ov.security_wp_open;
    let _ = topbar_bottom;

    match popup {
        ActivePopup::None => {}
        ActivePopup::QuickCapsule => {
            // Floating Ball compact quick capsule (fixed clean width, supports up to 16 enabled items + permanent 面板 & 退出)
            let cols = 4usize;
            let tile_w = 64.0 * s;
            let tile_h = 48.0 * s;
            let tile_gap = 7.0 * s;
            let pad = 12.0 * s;
            let pw = pad * 2.0 + cols as f32 * tile_w + (cols as f32 - 1.0) * tile_gap;
            let shown_items: Vec<ToolbarItemId> = visible_items.iter().copied().take(16).collect();
            let rows = ((shown_items.len().max(1) + cols - 1) / cols).max(1);
            let grid_h = rows as f32 * tile_h + (rows as f32 - 1.0) * tile_gap;
            let hdr_h = 24.0 * s;
            let foot_h = 30.0 * s;
            let ph = (pad * 2.0 + hdr_h + 10.0 * s + grid_h + 10.0 * s + foot_h).min((ch - margin * 2.0).max(180.0 * s));

            let bloom = (1.0 - pop_raw) * 10.0 * s;
            let host_rc = ov.ball_rect;
            let (l, dx) = match side_edge {
                SideEdge::Left => ((host_rc.right + 10.0 * s).clamp(margin, (cw - pw - margin).max(margin)), -bloom),
                SideEdge::Right => ((host_rc.left - pw - 10.0 * s).clamp(margin, (cw - pw - margin).max(margin)), bloom),
            };
            let cy = if (host_rc.bottom - host_rc.top) > 1.0 { (host_rc.top + host_rc.bottom) * 0.5 } else { ch * 0.45 };
            let t = (cy - ph * 0.5).clamp(margin, (ch - ph - margin).max(margin));
            let base_rc = d2d_rect(l, t, l + pw, t + ph);
            let rc = d2d_rect(base_rc.left + dx, base_rc.top, base_rc.right + dx, base_rc.bottom);
            if is_open_logical { ov.popup_rect = base_rc; }
            draw_glass_surface(rt, brush, rc, 15.0 * s, pop_a, true, s);

            let in_l = rc.left + pad;
            let in_r = rc.right - pad;
            let mut y = rc.top + pad;

            let dot_col = if ui.is_relay_only { rgba(255, 180, 0, pop_a) } else if ui.rtt_ms < 65.0 { rgba(48, 209, 88, pop_a) } else { rgba(255, 159, 10, pop_a) };
            brush.SetColor(&dot_col);
            rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(in_l + 6.0 * s, y + hdr_h * 0.5), radiusX: 3.2 * s, radiusY: 3.2 * s }, brush);
            let meta = format!("{:.0}ms · {:.0}fps", ui.rtt_ms, ui.fps);
            draw_text(rt, brush, &fonts.mono, &meta, d2d_rect(in_l + 15.0 * s, y, in_r - 28.0 * s, y + hdr_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
            let cls_rc = d2d_rect(in_r - 22.0 * s, y + 1.0 * s, in_r, y + 23.0 * s);
            draw_glass_card(rt, brush, cls_rc, 11.0 * s, pop_a, hovered_now == UiHitId::ClosePopup, s);
            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Close, (cls_rc.left + cls_rc.right) * 0.5, (cls_rc.top + cls_rc.bottom) * 0.5, 9.5 * s, txt_pri);
            if is_open_logical { ov.hit_boxes.push(HitBox { rect: cls_rc, id: UiHitId::ClosePopup }); }
            y += hdr_h + 10.0 * s;

            for (idx, &item) in shown_items.iter().enumerate() {
                let r_i = idx / cols;
                let c_i = idx % cols;
                let tx = in_l + c_i as f32 * (tile_w + tile_gap);
                let ty = y + r_i as f32 * (tile_h + tile_gap);
                let trc = d2d_rect(tx, ty, tx + tile_w, ty + tile_h);
                let (id, ic, active, _) = direct_item_meta(item, ui, is_fs, annotate_on, mouse_locked_now, vsync_on, scale_fill_now, pinned_now);
                let vdd_disabled = quick_capsule_item_disabled(item, &ui.vdd_status);
                let active = !vdd_disabled && active;
                let hov = !vdd_disabled && hovered_now == id;
                if active {
                    fill_rrect(rt, brush, trc, 10.0 * s, rgba(10, 132, 255, if hov { 0.34 } else { 0.22 } * pop_a));
                    stroke_rrect(rt, brush, trc, 10.0 * s, rgba(10, 132, 255, 0.65 * pop_a), 0.95 * s);
                } else {
                    draw_glass_card(rt, brush, trc, 10.0 * s, if vdd_disabled { pop_a * 0.42 } else { pop_a }, hov, s);
                }
                if !vdd_disabled {
                    if let Some((pid, el)) = pending_shimmer {
                        if pid == id { draw_action_shimmer(rt, brush, trc, 10.0 * s, el, pop_a); }
                    }
                }
                let dim_txt = rgba(156, 165, 182, 0.55 * pop_a);
                let icon_col = if vdd_disabled { dim_txt } else if active { rgba(100, 182, 255, pop_a) } else { txt_pri };
                let label_col = if vdd_disabled { dim_txt } else if active { rgba(124, 196, 255, pop_a) } else { txt_pri };
                draw_vector_icon(factory, rt, brush, st_ref, ic, (trc.left + trc.right) * 0.5, trc.top + 17.0 * s, 14.0 * s, icon_col);
                draw_text(rt, brush, &fonts.tile, item.short_label(), d2d_rect(trc.left + 2.0 * s, trc.top + 29.0 * s, trc.right - 2.0 * s, trc.bottom - 2.0 * s), label_col, DWRITE_TEXT_ALIGNMENT_CENTER);
                if is_open_logical && !vdd_disabled { ov.hit_boxes.push(HitBox { rect: trc, id }); }
            }
            y = rc.bottom - pad - foot_h;

            // Permanent footer: Mode switchers + Control Hub + Exit
            let foot_btns = [
                (UiHitId::SetBarMode(BarMode::TopBar), "横条", false),
                (UiHitId::SetSideRail(SideEdge::Left), "左侧", false),
                (UiHitId::SetSideRail(SideEdge::Right), "右侧", false),
                (UiHitId::ToggleControlHub, "面板", false),
                (UiHitId::ExitSession, "退出", true),
            ];
            let f_gap = 6.0 * s;
            let fw = (in_r - in_l - f_gap * (foot_btns.len() as f32 - 1.0)) / foot_btns.len() as f32;
            for (i, (id, lbl, danger)) in foot_btns.iter().enumerate() {
                let fx = in_l + i as f32 * (fw + f_gap);
                let frc = d2d_rect(fx, y, fx + fw, y + foot_h);
                let hov = hovered_now == *id;
                if *danger {
                    fill_rrect(rt, brush, frc, 8.5 * s, if hov { rgba(225, 52, 52, 0.88 * pop_a) } else { rgba(225, 52, 52, 0.22 * pop_a) });
                    stroke_rrect(rt, brush, frc, 8.5 * s, rgba(255, 110, 106, 0.34 * pop_a), 0.85 * s);
                } else {
                    draw_glass_card(rt, brush, frc, 8.5 * s, pop_a, hov, s);
                }
                draw_text(rt, brush, &fonts.sub, lbl, frc, if *danger { if hov { rgba(255, 255, 255, pop_a) } else { rgba(255, 140, 136, pop_a) } } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                if is_open_logical { ov.hit_boxes.push(HitBox { rect: frc, id: *id }); }
            }
        }
        ActivePopup::ContextMenu { x, y } => {
            let pw = 196.0 * s;
            let row_h = 30.0 * s;
            let pad = 8.0 * s;
            let ph = pad * 2.0 + row_h * 7.0 + 18.0 * s;
            let ml = x.clamp(margin, (cw - pw - margin).max(margin));
            let mt = y.clamp(margin, (ch - ph - margin).max(margin));
            let bloom_y = -(1.0 - pop_raw) * 8.0 * s;
            let base_rc = d2d_rect(ml, mt, ml + pw, mt + ph);
            let rc = d2d_rect(ml, mt + bloom_y, ml + pw, mt + ph + bloom_y);
            if is_open_logical { ov.popup_rect = base_rc; }
            draw_glass_surface(rt, brush, rc, 13.0 * s, pop_a, true, s);

            let in_l = rc.left + pad;
            let in_r = rc.right - pad;
            let mut cy = rc.top + pad;

            let mode_rows = [
                (UiHitId::SetBarMode(BarMode::TopBar), IconKind::Layout, "顶部横条", mode_now == BarMode::TopBar),
                (UiHitId::SetSideRail(SideEdge::Left), IconKind::SideLeft, "左侧栏", mode_now == BarMode::SideRail && side_edge == SideEdge::Left),
                (UiHitId::SetSideRail(SideEdge::Right), IconKind::SideRight, "右侧栏", mode_now == BarMode::SideRail && side_edge == SideEdge::Right),
                (UiHitId::SetBarMode(BarMode::FloatingBall), IconKind::Ball, "悬浮球", mode_now == BarMode::FloatingBall),
            ];
            for (id, ic, lbl, active) in mode_rows {
                let rrc = d2d_rect(in_l, cy, in_r, cy + row_h);
                if hovered_now == id { fill_rrect(rt, brush, rrc, 8.0 * s, card_hov); }
                else if active { fill_rrect(rt, brush, rrc, 8.0 * s, active_bg); }
                draw_vector_icon(factory, rt, brush, st_ref, ic, in_l + 14.0 * s, cy + row_h * 0.5, 13.0 * s, if active { accent } else { txt_sec });
                draw_text(rt, brush, if active { &fonts.body_bold } else { &fonts.body }, lbl, d2d_rect(in_l + 28.0 * s, cy, in_r - 22.0 * s, cy + row_h), if active { rgba(110, 190, 255, pop_a) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_LEADING);
                if active {
                    draw_vector_icon(factory, rt, brush, st_ref, IconKind::Check, in_r - 12.0 * s, cy + row_h * 0.5, 10.5 * s, accent);
                }
                if is_open_logical { ov.hit_boxes.push(HitBox { rect: rrc, id }); }
                cy += row_h;
            }

            cy += 4.0 * s;
            brush.SetColor(&div_col);
            rt.DrawLine(d2d_pt(in_l + 6.0 * s, cy), d2d_pt(in_r - 6.0 * s, cy), brush, 0.8 * s, None);
            cy += 5.0 * s;

            let align_opts = [
                (UiHitId::SetTopBarAlign(TopBarAlign::Left), "靠左", mode_now == BarMode::TopBar && ov.cfg.topbar_align == TopBarAlign::Left),
                (UiHitId::SetTopBarAlign(TopBarAlign::Center), "居中", mode_now == BarMode::TopBar && ov.cfg.topbar_align == TopBarAlign::Center),
                (UiHitId::SetTopBarAlign(TopBarAlign::Right), "靠右", mode_now == BarMode::TopBar && ov.cfg.topbar_align == TopBarAlign::Right),
            ];
            let aw = (in_r - in_l - 8.0 * s) / 3.0;
            for (i, (id, lbl, active)) in align_opts.iter().enumerate() {
                let ax = in_l + i as f32 * (aw + 4.0 * s);
                let arc = d2d_rect(ax, cy + 2.0 * s, ax + aw, cy + row_h - 2.0 * s);
                if *active { draw_active_pill(arc, 7.5 * s, pop_a); }
                else { draw_glass_card(rt, brush, arc, 7.5 * s, pop_a, hovered_now == *id, s); }
                draw_text(rt, brush, if *active { &fonts.body_bold } else { &fonts.sub }, lbl, arc, if *active { rgba(255, 255, 255, pop_a) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                if is_open_logical { ov.hit_boxes.push(HitBox { rect: arc, id: *id }); }
            }
            cy += row_h + 4.0 * s;

            let pin_rc = d2d_rect(in_l, cy, in_r, cy + row_h);
            if hovered_now == UiHitId::TopbarTogglePin { fill_rrect(rt, brush, pin_rc, 8.0 * s, card_hov); }
            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Pin, in_l + 14.0 * s, cy + row_h * 0.5, 13.0 * s, txt_sec);
            draw_text(rt, brush, &fonts.body, if pinned_now { "自动隐藏" } else { "固定显示" }, d2d_rect(in_l + 28.0 * s, cy, in_r - 8.0 * s, cy + row_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
            if is_open_logical { ov.hit_boxes.push(HitBox { rect: pin_rc, id: UiHitId::TopbarTogglePin }); }
            cy += row_h + 3.0 * s;

            let lay_rc = d2d_rect(in_l, cy, in_r, cy + row_h);
            if hovered_now == UiHitId::OpenLayoutTab { fill_rrect(rt, brush, lay_rc, 8.0 * s, card_hov); }
            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Sliders, in_l + 14.0 * s, cy + row_h * 0.5, 13.0 * s, accent);
            draw_text(rt, brush, &fonts.body_bold, "自定义布局", d2d_rect(in_l + 28.0 * s, cy, in_r - 8.0 * s, cy + row_h), rgba(110, 190, 255, pop_a), DWRITE_TEXT_ALIGNMENT_LEADING);
            if is_open_logical { ov.hit_boxes.push(HitBox { rect: lay_rc, id: UiHitId::OpenLayoutTab }); }
        }
        ActivePopup::ControlHub(tab) => {
            // ONE UNIFIED FIXED WINDOW GEOMETRY across all 7 tabs (ZERO width/height/button jump!)
            let pw = (408.0 * s).min((cw - margin * 2.0).max(320.0 * s));
            let max_h = (ch - margin * 2.0 - 54.0 * s).max(290.0 * s);
            let ph = (508.0 * s).min(max_h);
            let (base_rc, dx, dy) = anchor_unified(pw, ph);
            let rc = d2d_rect(base_rc.left + dx, base_rc.top + dy, base_rc.right + dx, base_rc.bottom + dy);
            if is_open_logical { ov.popup_rect = base_rc; }

            let clip_outer = d2d_rect(rc.left - 4.0 * s, rc.top - 4.0 * s, rc.right + 4.0 * s, rc.bottom + 4.0 * s);
            rt.PushAxisAlignedClip(&clip_outer, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            draw_glass_surface(rt, brush, rc, 15.0 * s, pop_a, true, s);

            let pad = 14.0 * s;
            let in_l = rc.left + pad;
            let in_r = rc.right - pad;
            let in_w = in_r - in_l;
            let mut y = rc.top + pad;
            let bottom_limit = rc.bottom - pad;

            // Fixed Header Strip
            let hdr_h = 26.0 * s;
            let dot_col = if ui.is_relay_only { rgba(255, 159, 10, pop_a) } else if ui.rtt_ms < 80.0 { rgba(48, 209, 88, pop_a) } else { rgba(255, 159, 10, pop_a) };
            brush.SetColor(&dot_col);
            rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(in_l + 6.0 * s, y + hdr_h * 0.5), radiusX: 3.3 * s, radiusY: 3.3 * s }, brush);
            let route_hdr = if ui.route_label.is_empty() { "直连".to_string() } else { ui.route_label.clone() };
            draw_text(rt, brush, &fonts.body_bold, &route_hdr, d2d_rect(in_l + 15.0 * s, y, in_l + 156.0 * s, y + hdr_h), txt_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
            let live_meta = format!("{:.0}ms · {:.0}fps", ui.rtt_ms, ui.fps);
            let cls_rc = d2d_rect(in_r - 24.0 * s, y + 1.0 * s, in_r, y + 25.0 * s);
            draw_text(rt, brush, &fonts.sub, &live_meta, d2d_rect(in_l + 148.0 * s, y, cls_rc.left - 8.0 * s, y + hdr_h), txt_sec, DWRITE_TEXT_ALIGNMENT_TRAILING);
            draw_glass_card(rt, brush, cls_rc, 12.0 * s, pop_a, hovered_now == UiHitId::ClosePopup, s);
            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Close, (cls_rc.left + cls_rc.right) * 0.5, (cls_rc.top + cls_rc.bottom) * 0.5, 10.5 * s, txt_pri);
            if is_open_logical { ov.hit_boxes.push(HitBox { rect: cls_rc, id: UiHitId::ClosePopup }); }
            y += hdr_h + 10.0 * s;

            // Fixed 7-Tab Segmented Bar with silky weighted sliding active pill (never moves!)
            let tab_bar_h = 32.0 * s;
            let tab_bar_rc = d2d_rect(in_l, y, in_r, y + tab_bar_h);
            draw_glass_card(rt, brush, tab_bar_rc, 10.0 * s, pop_a, false, s);
            let tab_cnt = HubTab::ALL.len() as f32;
            let tab_w = (in_w - 6.0 * s) / tab_cnt;
            let ind_x = in_l + 3.0 * s + tab_ind_val.clamp(0.0, tab_cnt - 1.0) * tab_w;
            let ind_rc = d2d_rect(ind_x, y + 3.0 * s, ind_x + tab_w, y + tab_bar_h - 3.0 * s);
            draw_active_pill(ind_rc, 8.0 * s, pop_a);
            for (i, &t) in HubTab::ALL.iter().enumerate() {
                let tx = in_l + 3.0 * s + i as f32 * tab_w;
                let trc = d2d_rect(tx, y + 3.0 * s, tx + tab_w, y + tab_bar_h - 3.0 * s);
                let sel = t == tab;
                let tid = UiHitId::SelectHubTab(t);
                if !sel && hovered_now == tid {
                    fill_rrect(rt, brush, trc, 8.0 * s, rgba(255, 255, 255, 0.08 * pop_a));
                }
                draw_text(rt, brush, if sel { &fonts.body_bold } else { &fonts.sub }, t.label(), trc, if sel { rgba(255, 255, 255, pop_a) } else { txt_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                if is_open_logical { ov.hit_boxes.push(HitBox { rect: trc, id: tid }); }
            }
            y += tab_bar_h + 12.0 * s;

            // Restrained zero-jump cross-fade (micro 2px vertical settle only — buttons stay dead-steady!)
            let body_a = pop_a * (0.55 + 0.45 * tab_fade_val);
            let body_top = y;
            let body_bottom = bottom_limit;
            let body_view_h = (body_bottom - body_top).max(1.0);
            let settle_dy = (1.0 - tab_fade_val) * 2.5 * s;
            let uses_body_scroll = matches!(
                tab,
                HubTab::Quick | HubTab::Quality | HubTab::Screen | HubTab::Network
            ) || (tab == HubTab::Security && !security_wp_open);
            let body_vp = d2d_rect(in_l, body_top, in_r, body_bottom.max(body_top));
            let body_sb_w = 5.0 * s;
            let body_content_h = if uses_body_scroll {
                control_hub_body_content_height(
                    tab,
                    ui.view_only,
                    ui.host_session_locked,
                    ui.auto_unlock_configured,
                    cfg!(feature = "dev-telemetry"),
                    s,
                )
            } else {
                0.0
            };
            let body_max_scroll = if uses_body_scroll {
                (body_content_h - body_view_h).max(0.0)
            } else {
                0.0
            };
            let body_has_sb = uses_body_scroll && body_max_scroll > 1.0;
            let body_scroll_y = if body_has_sb {
                next_scroll_vp = body_vp;
                next_max_scroll = body_max_scroll;
                cur_scroll_y.clamp(0.0, body_max_scroll)
            } else {
                0.0
            };
            if uses_body_scroll {
                rt.PushAxisAlignedClip(&body_vp, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                y = body_top + settle_dy - body_scroll_y;
            } else {
                y = body_top + settle_dy;
            }
            let bl = in_l;
            let br = if body_has_sb { in_r - body_sb_w - 3.0 * s } else { in_r };
            let bw_in = br - bl;
            let c_hov = rgba(255, 255, 255, 0.105 * body_a);
            let t_pri = rgba(244, 247, 252, 0.96 * body_a);
            let t_sec = rgba(156, 165, 182, 0.92 * body_a);
            let acc = rgba(10, 132, 255, body_a);
            let d_col = rgba(255, 255, 255, 0.075 * body_a);
            let row_h = 38.0 * s;

            #[inline]
            fn push_clipped_hit(
                hit_boxes: &mut Vec<HitBox>,
                is_open_logical: bool,
                clip_top: f32,
                clip_bottom: f32,
                s: f32,
                r: D2D_RECT_F,
                id: UiHitId,
            ) {
                if !is_open_logical {
                    return;
                }
                let ht = r.top.max(clip_top);
                let hb = r.bottom.min(clip_bottom);
                if hb > ht + 4.0 * s && r.right > r.left {
                    hit_boxes.push(HitBox {
                        rect: d2d_rect(r.left, ht, r.right, hb),
                        id,
                    });
                }
            }

            let mut push_hit = |r: D2D_RECT_F, id: UiHitId| {
                // Always intersect every Control Hub body hit rect with `[body_top, bottom_limit]`
                // so invisible clipped controls can never receive clicks.
                push_clipped_hit(&mut ov.hit_boxes, is_open_logical, body_top, bottom_limit, s, r, id);
            };

            match tab {
                HubTab::Quick => {
                    let tile_gap = 8.0 * s;
                    let tile_w = (bw_in - tile_gap * 3.0) / 4.0;
                    let tile_h = 56.0 * s;
                    let draw_tile = |col_i: usize, row_y: f32, id: UiHitId, icon: IconKind, label: &str, active: bool, danger: bool, push_hit: &mut dyn FnMut(D2D_RECT_F, UiHitId)| {
                        let x0 = bl + col_i as f32 * (tile_w + tile_gap);
                        let trc = d2d_rect(x0, row_y, x0 + tile_w, row_y + tile_h);
                        let hov = hovered_now == id;
                        if danger && hov {
                            fill_rrect(rt, brush, trc, 10.0 * s, rgba(215, 50, 50, 0.88 * body_a));
                            stroke_rrect(rt, brush, trc, 10.0 * s, rgba(255, 130, 126, 0.55 * body_a), 0.9 * s);
                        } else if active {
                            fill_rrect(rt, brush, trc, 10.0 * s, rgba(10, 132, 255, if hov { 0.34 } else { 0.22 } * body_a));
                            stroke_rrect(rt, brush, trc, 10.0 * s, rgba(10, 132, 255, 0.65 * body_a), 1.0 * s);
                        } else {
                            draw_glass_card(rt, brush, trc, 10.0 * s, body_a, hov, s);
                        }
                        let ic_col = if danger && hov { rgba(255, 255, 255, body_a) } else if danger { rgba(255, 92, 88, 0.96 * body_a) } else if active { rgba(94, 176, 255, body_a) } else { t_pri };
                        draw_vector_icon(factory, rt, brush, st_ref, icon, (trc.left + trc.right) * 0.5, trc.top + 20.0 * s, 16.5 * s, ic_col);
                        draw_text(rt, brush, &fonts.tile, label, d2d_rect(trc.left + 2.0 * s, trc.top + 34.0 * s, trc.right - 2.0 * s, trc.bottom - 3.0 * s), if active { rgba(120, 194, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        push_hit(trc, id);
                    };

                    draw_tile(0, y, UiHitId::ExitSession, IconKind::Power, "退出远控", false, true, &mut push_hit);
                    draw_tile(1, y, UiHitId::ToggleFullscreen, IconKind::Fullscreen, if is_fs { "退出全屏" } else { "画面全屏" }, is_fs, false, &mut push_hit);
                    draw_tile(2, y, UiHitId::ToggleMute, if ui.muted { IconKind::SpeakerOff } else { IconKind::SpeakerOn }, "声音", !ui.muted, false, &mut push_hit);
                    draw_tile(3, y, UiHitId::ToggleViewMode, IconKind::Eye, "仅观看", ui.view_only, false, &mut push_hit);
                    y += tile_h + tile_gap;

                    if !ui.view_only {
                        let disp_lbl = if ui.display_count > 1 { format!("屏{}/{}", ui.active_display + 1, ui.display_count) } else { "切换屏幕".into() };
                        draw_tile(0, y, UiHitId::NextScreen, IconKind::Displays, &disp_lbl, false, false, &mut push_hit);
                        draw_tile(1, y, UiHitId::TogglePrivacy, IconKind::Shield, "隐私防窥", ui.privacy_active, false, &mut push_hit);
                        draw_tile(2, y, UiHitId::OpenFiles, IconKind::Folder, "下载目录", false, false, &mut push_hit);
                        draw_tile(3, y, UiHitId::MinimizeWindow, IconKind::Minimize, "最小化", false, false, &mut push_hit);
                    } else {
                        draw_tile(0, y, UiHitId::ToggleAnnotate, IconKind::Pen, if annotate_on { "关闭批注" } else { "屏幕批注" }, annotate_on, false, &mut push_hit);
                        draw_tile(1, y, UiHitId::ClearAnnotations, IconKind::Refresh, "清除批注", false, false, &mut push_hit);
                        draw_tile(2, y, UiHitId::OpenFiles, IconKind::Folder, "下载目录", false, false, &mut push_hit);
                        draw_tile(3, y, UiHitId::MinimizeWindow, IconKind::Minimize, "最小化", false, false, &mut push_hit);
                    }
                    y += tile_h + 12.0 * s;

                    // Quick 3-switch card (fills unified 508px frame cleanly & usefully!)
                    if !ui.view_only {
                        let q_switches = [
                            (UiHitId::ToggleClipboard, IconKind::Clipboard, "剪贴板同步", sw_clip),
                            (UiHitId::ToggleHostMute, IconKind::SpeakerOff, "被控静音", sw_host_mute),
                            (UiHitId::ToggleNetHud, IconKind::Signal, "左上角网络浮窗", sw_net_hud),
                        ];
                        draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + row_h * 3.0), 10.0 * s, body_a, false, s);
                        for (i, (id, ic, lbl, sw_p)) in q_switches.iter().enumerate() {
                            let ry = y + i as f32 * row_h;
                            let rrc = d2d_rect(bl, ry, br, ry + row_h);
                            if hovered_now == *id { fill_rrect(rt, brush, rrc, 9.5 * s, c_hov); }
                            draw_vector_icon(factory, rt, brush, st_ref, *ic, bl + 18.0 * s, ry + row_h * 0.5, 14.5 * s, t_sec);
                            draw_text(rt, brush, &fonts.body, lbl, d2d_rect(bl + 36.0 * s, ry, br - 58.0 * s, ry + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            draw_toggle_switch(rt, brush, switch_rect(br, ry, row_h), *sw_p, body_a, s);
                            if i < 2 {
                                brush.SetColor(&d_col);
                                rt.DrawLine(d2d_pt(bl + 36.0 * s, ry + row_h), d2d_pt(br - 12.0 * s, ry + row_h), brush, 0.8 * s, None);
                            }
                            push_hit(rrc, *id);
                        }
                        y += row_h * 3.0 + 12.0 * s;
                    }

                    if !ui.view_only {
                        draw_text(rt, brush, &fonts.section, "快捷指令", d2d_rect(bl + 2.0 * s, y, br, y + 14.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                        y += 18.0 * s;
                        let quick_sys = [
                            (UiHitId::ShowDesktop, "显示桌面"),
                            (UiHitId::TaskManager, "任务管理"),
                            (UiHitId::SendCad, "CAD"),
                            (UiHitId::LockWorkstation, "锁屏"),
                        ];
                        let qg = 7.0 * s;
                        let qw = (bw_in - qg * 3.0) / 4.0;
                        for (i, (id, lbl)) in quick_sys.iter().enumerate() {
                            let qx = bl + i as f32 * (qw + qg);
                            let qrc = d2d_rect(qx, y, qx + qw, y + 34.0 * s);
                            draw_glass_card(rt, brush, qrc, 9.0 * s, body_a, hovered_now == *id, s);
                            draw_text(rt, brush, &fonts.sub, lbl, qrc, t_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                            push_hit(qrc, *id);
                        }
                        y += 44.0 * s;
                    }

                    {
                        let idr_rc = d2d_rect(bl, y, br, y + 36.0 * s);
                        draw_glass_card(rt, brush, idr_rc, 10.0 * s, body_a, hovered_now == UiHitId::RequestIdr, s);
                        if let Some((pid, el)) = pending_shimmer {
                            if pid == UiHitId::RequestIdr { draw_action_shimmer(rt, brush, idr_rc, 10.0 * s, el, body_a); }
                        }
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::Refresh, bl + 18.0 * s, y + 18.0 * s, 14.0 * s, acc);
                        draw_text(rt, brush, &fonts.body, "刷新画面", d2d_rect(bl + 36.0 * s, y, br - 12.0 * s, y + 36.0 * s), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                        push_hit(idr_rc, UiHitId::RequestIdr);
                        y += 44.0 * s;
                    }

                    if cfg!(feature = "dev-telemetry") {
                        let at_rc = d2d_rect(bl, y, br, y + 36.0 * s);
                        let at_bg = if ui.autotest_running { rgba(220, 38, 38, if hovered_now == UiHitId::ToggleAutoTest { 0.52 } else { 0.34 } * body_a) } else { rgba(2, 132, 199, if hovered_now == UiHitId::ToggleAutoTest { 0.45 } else { 0.24 } * body_a) };
                        fill_rrect(rt, brush, at_rc, 10.0 * s, at_bg);
                        stroke_rrect(rt, brush, at_rc, 10.0 * s, if ui.autotest_running { rgba(248, 113, 113, 0.55 * body_a) } else { rgba(56, 189, 248, 0.50 * body_a) }, 0.9 * s);
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::Refresh, bl + 18.0 * s, y + 18.0 * s, 14.0 * s, if ui.autotest_running { rgba(254, 202, 202, body_a) } else { rgba(125, 211, 252, body_a) });
                        draw_text(rt, brush, &fonts.body_bold, if ui.autotest_running { "停止自测" } else { "Dev 全功能自测" }, d2d_rect(bl + 36.0 * s, y, br - 12.0 * s, y + 36.0 * s), rgba(248, 250, 252, body_a), DWRITE_TEXT_ALIGNMENT_LEADING);
                        push_hit(at_rc, UiHitId::ToggleAutoTest);
                    }
                }
                HubTab::Quality => {
                    draw_text(rt, brush, &fonts.section, "帧率", d2d_rect(bl + 2.0 * s, y, br, y + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 18.0 * s;
                    let seg_h = 34.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + seg_h), 10.0 * s, body_a, false, s);
                    let fps_opts = [
                        (UiHitId::Fps30, "30", 30u32),
                        (UiHitId::Fps60, "60", 60u32),
                        (UiHitId::Fps90, "90", 90u32),
                        (UiHitId::Fps120, "120", 120u32),
                        (UiHitId::Fps144, "144", 144u32),
                        (UiHitId::FpsUnlimited, "无限制", qlink_proto::quality::UNLIMITED_FPS),
                    ];
                    let fw_seg = (bw_in - 6.0 * s) / fps_opts.len() as f32;
                    for (i, (id, lbl, val)) in fps_opts.iter().enumerate() {
                        let x0 = bl + 3.0 * s + i as f32 * fw_seg;
                        let frc = d2d_rect(x0, y + 3.0 * s, x0 + fw_seg, y + seg_h - 3.0 * s);
                        let sel = if *val >= qlink_proto::quality::UNLIMITED_FPS {
                            ui.target_fps >= qlink_proto::quality::UNLIMITED_FPS
                        } else {
                            ui.target_fps == *val
                        };
                        if sel { draw_active_pill(frc, 8.0 * s, body_a); }
                        else if hovered_now == *id { fill_rrect(rt, brush, frc, 8.0 * s, c_hov); }
                        draw_text(rt, brush, if sel { &fonts.body_bold } else { &fonts.sub }, lbl, frc, if sel { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        push_hit(frc, *id);
                    }
                    y += seg_h + 12.0 * s;

                    draw_text(rt, brush, &fonts.section, "画质", d2d_rect(bl + 2.0 * s, y, br, y + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 18.0 * s;
                    let q_seg_h = 46.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + q_seg_h), 10.0 * s, body_a, false, s);
                    let q_opts = [
                        (UiHitId::QualityAuto, "自动", "智能", 0u8),
                        (UiHitId::QualitySmooth, "流畅", "6M", 1u8),
                        (UiHitId::QualityHd, "高清", "14M", 2u8),
                        (UiHitId::QualityUhd, "超清", "24M", 3u8),
                        (UiHitId::QualityOriginal, "原画", "40M", 4u8),
                        (UiHitId::Quality4k, "4K", "60M", 5u8),
                    ];
                    let qw_seg = (bw_in - 6.0 * s) / q_opts.len() as f32;
                    for (i, (id, lbl, sub, idx)) in q_opts.iter().enumerate() {
                        let x0 = bl + 3.0 * s + i as f32 * qw_seg;
                        let qrc = d2d_rect(x0, y + 3.0 * s, x0 + qw_seg, y + q_seg_h - 3.0 * s);
                        let sel = ui.quality_idx == *idx;
                        if sel { draw_active_pill(qrc, 8.0 * s, body_a); }
                        else if hovered_now == *id { fill_rrect(rt, brush, qrc, 8.0 * s, c_hov); }
                        draw_text(rt, brush, if sel { &fonts.body_bold } else { &fonts.body }, lbl, d2d_rect(qrc.left, qrc.top + 3.0 * s, qrc.right, qrc.top + 23.0 * s), if sel { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        draw_text(rt, brush, &fonts.tile, sub, d2d_rect(qrc.left, qrc.top + 22.0 * s, qrc.right, qrc.bottom - 2.0 * s), if sel { rgba(235, 245, 255, 0.90 * body_a) } else { t_sec }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        push_hit(qrc, *id);
                    }
                    y += q_seg_h + 12.0 * s;

                    draw_text(rt, brush, &fonts.section, "色彩", d2d_rect(bl + 2.0 * s, y, br, y + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 18.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + seg_h), 10.0 * s, body_a, false, s);
                    let half_w = (bw_in - 6.0 * s) * 0.5;
                    let c0 = d2d_rect(bl + 3.0 * s, y + 3.0 * s, bl + 3.0 * s + half_w, y + seg_h - 3.0 * s);
                    let c1 = d2d_rect(bl + 3.0 * s + half_w, y + 3.0 * s, br - 3.0 * s, y + seg_h - 3.0 * s);
                    if !ui.true_color_444 {
                        draw_active_pill(c0, 8.0 * s, body_a);
                        if hovered_now == UiHitId::ColorTrue444 { fill_rrect(rt, brush, c1, 8.0 * s, c_hov); }
                    } else {
                        draw_active_pill(c1, 8.0 * s, body_a);
                        if hovered_now == UiHitId::ColorStandard { fill_rrect(rt, brush, c0, 8.0 * s, c_hov); }
                    }
                    draw_text(rt, brush, &fonts.body_bold, "常规 4:2:0", c0, if !ui.true_color_444 { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                    draw_text(rt, brush, &fonts.body_bold, "真彩 4:4:4", c1, if ui.true_color_444 { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                    push_hit(c0, UiHitId::ColorStandard);
                    push_hit(c1, UiHitId::ColorTrue444);
                    y += seg_h + 12.0 * s;

                    // Grouped Quality Switches (VSync + Relay Assist)
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + row_h * 2.0), 10.0 * s, body_a, false, s);
                    let r1 = d2d_rect(bl, y, br, y + row_h);
                    if hovered_now == UiHitId::ToggleVsync { fill_rrect(rt, brush, r1, 9.5 * s, c_hov); }
                    draw_vector_icon(factory, rt, brush, st_ref, IconKind::Displays, bl + 18.0 * s, y + row_h * 0.5, 14.5 * s, if vsync_on { acc } else { t_sec });
                    draw_text(rt, brush, &fonts.body, "垂直同步", d2d_rect(bl + 36.0 * s, y, br - 58.0 * s, y + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                    draw_toggle_switch(rt, brush, switch_rect(br, y, row_h), sw_vsync, body_a, s);
                    push_hit(r1, UiHitId::ToggleVsync);
                    brush.SetColor(&d_col);
                    rt.DrawLine(d2d_pt(bl + 36.0 * s, y + row_h), d2d_pt(br - 12.0 * s, y + row_h), brush, 0.8 * s, None);

                    let r2 = d2d_rect(bl, y + row_h, br, y + row_h * 2.0);
                    if hovered_now == UiHitId::ToggleRelayAssist { fill_rrect(rt, brush, r2, 9.5 * s, c_hov); }
                    draw_vector_icon(factory, rt, brush, st_ref, IconKind::Signal, bl + 18.0 * s, y + row_h * 1.5, 14.5 * s, if ui.is_relay_only { rgba(255, 180, 0, body_a) } else if ui.relay_assist { acc } else { t_sec });
                    draw_text(rt, brush, &fonts.body, "中转辅助", d2d_rect(bl + 36.0 * s, y + row_h, br - 58.0 * s, y + row_h * 2.0), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                    draw_toggle_switch(rt, brush, switch_rect(br, y + row_h, row_h), sw_relay, body_a, s);
                    push_hit(r2, UiHitId::ToggleRelayAssist);
                    y += row_h * 2.0 + 12.0 * s;

                    {
                        let idr_rc = d2d_rect(bl, y, br, y + 36.0 * s);
                        draw_glass_card(rt, brush, idr_rc, 10.0 * s, body_a, hovered_now == UiHitId::RequestIdr, s);
                        if let Some((pid, el)) = pending_shimmer {
                            if pid == UiHitId::RequestIdr { draw_action_shimmer(rt, brush, idr_rc, 10.0 * s, el, body_a); }
                        }
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::Refresh, bl + 18.0 * s, y + 18.0 * s, 14.0 * s, acc);
                        draw_text(rt, brush, &fonts.body, "刷新画面", d2d_rect(bl + 36.0 * s, y, br - 12.0 * s, y + 36.0 * s), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                        push_hit(idr_rc, UiHitId::RequestIdr);
                    }
                }
                HubTab::Screen => {
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + row_h * 2.0), 10.0 * s, body_a, false, s);
                    let fs_r = d2d_rect(bl, y, br, y + row_h);
                    if hovered_now == UiHitId::ToggleFullscreen { fill_rrect(rt, brush, fs_r, 9.5 * s, c_hov); }
                    draw_vector_icon(factory, rt, brush, st_ref, IconKind::Fullscreen, bl + 18.0 * s, y + row_h * 0.5, 14.5 * s, t_sec);
                    draw_text(rt, brush, &fonts.body, "画面全屏", d2d_rect(bl + 36.0 * s, y, br - 58.0 * s, y + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                    draw_toggle_switch(rt, brush, switch_rect(br, y, row_h), sw_fs, body_a, s);
                    push_hit(fs_r, UiHitId::ToggleFullscreen);
                    brush.SetColor(&d_col);
                    rt.DrawLine(d2d_pt(bl + 36.0 * s, y + row_h), d2d_pt(br - 12.0 * s, y + row_h), brush, 0.8 * s, None);

                    let sc_r = d2d_rect(bl, y + row_h, br, y + row_h * 2.0);
                    if hovered_now == UiHitId::ToggleScaleFill { fill_rrect(rt, brush, sc_r, 9.5 * s, c_hov); }
                    draw_vector_icon(factory, rt, brush, st_ref, IconKind::Displays, bl + 18.0 * s, y + row_h * 1.5, 14.5 * s, t_sec);
                    draw_text(rt, brush, &fonts.body, "拉伸铺满", d2d_rect(bl + 36.0 * s, y + row_h, br - 58.0 * s, y + row_h * 2.0), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                    draw_toggle_switch(rt, brush, switch_rect(br, y + row_h, row_h), sw_scale_fill, body_a, s);
                    push_hit(sc_r, UiHitId::ToggleScaleFill);
                    y += row_h * 2.0 + 12.0 * s;

                    draw_text(rt, brush, &fonts.section, "画面缩放", d2d_rect(bl + 2.0 * s, y, br, y + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 18.0 * s;
                    let seg_h = 34.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + seg_h), 10.0 * s, body_a, false, s);
                    let scale_opts = [
                        (UiHitId::Scale100, "100%", 100u32),
                        (UiHitId::Scale85, "85%", 85u32),
                        (UiHitId::Scale75, "75%", 75u32),
                        (UiHitId::Scale50, "50%", 50u32),
                    ];
                    let sw_seg = (bw_in - 6.0 * s) / 4.0;
                    for (i, (id, lbl, pct)) in scale_opts.iter().enumerate() {
                        let x0 = bl + 3.0 * s + i as f32 * sw_seg;
                        let src = d2d_rect(x0, y + 3.0 * s, x0 + sw_seg, y + seg_h - 3.0 * s);
                        let sel = ui.scale_pct == *pct || (ui.scale_pct == 0 && *pct == 100);
                        if sel { draw_active_pill(src, 8.0 * s, body_a); }
                        else if hovered_now == *id { fill_rrect(rt, brush, src, 8.0 * s, c_hov); }
                        draw_text(rt, brush, if sel { &fonts.body_bold } else { &fonts.body }, lbl, src, if sel { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        push_hit(src, *id);
                    }
                    y += seg_h + 12.0 * s;

                    draw_text(rt, brush, &fonts.section, &format!("多屏 ({}/{})", ui.active_display + 1, ui.display_count.max(1)), d2d_rect(bl + 2.0 * s, y, br, y + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 18.0 * s;
                    let bw = (bw_in - 8.0 * s) * 0.5;
                    let prev_rc = d2d_rect(bl, y, bl + bw, y + 35.0 * s);
                    let next_rc = d2d_rect(bl + bw + 8.0 * s, y, br, y + 35.0 * s);
                    draw_glass_card(rt, brush, prev_rc, 9.5 * s, body_a, hovered_now == UiHitId::PrevScreen, s);
                    draw_glass_card(rt, brush, next_rc, 9.5 * s, body_a, hovered_now == UiHitId::NextScreen, s);
                    draw_text(rt, brush, &fonts.body, "上一屏", prev_rc, t_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                    draw_text(rt, brush, &fonts.body, "下一屏", next_rc, t_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                    push_hit(prev_rc, UiHitId::PrevScreen);
                    push_hit(next_rc, UiHitId::NextScreen);
                    y += 47.0 * s;

                    let vdd_available = is_vdd_available(&ui.vdd_status);
                    let vdd_label = match ui.vdd_status.as_str() {
                        "active" if ui.vdd_solo_active => "虚拟屏 · 独占熄屏",
                        "active" => "虚拟屏 · 运行中",
                        "ready" => "虚拟屏 · 就绪",
                        "error" => "虚拟屏 · 驱动异常",
                        _ => "虚拟屏 · 不可用",
                    };
                    draw_text(rt, brush, &fonts.section, vdd_label, d2d_rect(bl + 2.0 * s, y, br, y + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 18.0 * s;
                    {
                        let vdd_ext_rc = d2d_rect(bl, y, bl + bw, y + 35.0 * s);
                        let vdd_solo_rc = d2d_rect(bl + bw + 8.0 * s, y, br, y + 35.0 * s);
                        if vdd_available {
                            draw_glass_card(rt, brush, vdd_ext_rc, 9.5 * s, body_a, hovered_now == UiHitId::VddCreateExtend, s);
                            if ui.vdd_solo_active {
                                draw_active_pill(vdd_solo_rc, 9.5 * s, body_a);
                            } else {
                                draw_glass_card(rt, brush, vdd_solo_rc, 9.5 * s, body_a, hovered_now == UiHitId::VddCreateSolo, s);
                            }
                            if let Some((pid, el)) = pending_shimmer {
                                if pid == UiHitId::VddCreateExtend { draw_action_shimmer(rt, brush, vdd_ext_rc, 9.5 * s, el, body_a); }
                                if pid == UiHitId::VddCreateSolo { draw_action_shimmer(rt, brush, vdd_solo_rc, 9.5 * s, el, body_a); }
                            }
                            draw_text(rt, brush, &fonts.body, "+ 扩展虚屏", vdd_ext_rc, t_pri, DWRITE_TEXT_ALIGNMENT_CENTER);
                            draw_text(rt, brush, if ui.vdd_solo_active { &fonts.body_bold } else { &fonts.body }, "独占熄屏", vdd_solo_rc, if ui.vdd_solo_active { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                            push_hit(vdd_ext_rc, UiHitId::VddCreateExtend);
                            push_hit(vdd_solo_rc, UiHitId::VddCreateSolo);
                        } else {
                            let dim_a = body_a * 0.42;
                            let dim_txt = rgba(156, 165, 182, 0.55 * body_a);
                            draw_glass_card(rt, brush, vdd_ext_rc, 9.5 * s, dim_a, false, s);
                            draw_glass_card(rt, brush, vdd_solo_rc, 9.5 * s, dim_a, false, s);
                            draw_text(rt, brush, &fonts.body, "+ 扩展虚屏", vdd_ext_rc, dim_txt, DWRITE_TEXT_ALIGNMENT_CENTER);
                            draw_text(rt, brush, &fonts.body, "独占熄屏", vdd_solo_rc, dim_txt, DWRITE_TEXT_ALIGNMENT_CENTER);
                        }
                        y += 43.0 * s;
                    }
                    {
                        let vdd_off_rc = d2d_rect(bl, y, br, y + 34.0 * s);
                        if vdd_available {
                            draw_glass_card(rt, brush, vdd_off_rc, 9.5 * s, body_a, hovered_now == UiHitId::VddDestroyAll, s);
                            draw_text(rt, brush, &fonts.body, "关闭虚拟屏", vdd_off_rc, t_sec, DWRITE_TEXT_ALIGNMENT_CENTER);
                            push_hit(vdd_off_rc, UiHitId::VddDestroyAll);
                        } else {
                            let hint = match ui.vdd_status.as_str() {
                                "error" => "被控端虚拟屏驱动异常，请在被控端修复驱动",
                                _ => "被控端未安装虚拟屏驱动，暂不可创建虚拟屏",
                            };
                            draw_glass_card(rt, brush, vdd_off_rc, 9.5 * s, body_a * 0.42, false, s);
                            draw_text(rt, brush, &fonts.tile, hint, vdd_off_rc, rgba(156, 165, 182, 0.78 * body_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                        }
                    }
                }
                HubTab::Security => {
                    if !security_wp_open {
                        let rows = [
                            (UiHitId::ToggleLockOnDisconnect, IconKind::Lock, "断开锁屏", sw_lock_disc),
                            (UiHitId::ToggleAutoUnlock, IconKind::Lock, "自动解锁", sw_auto_unlock),
                            (UiHitId::ToggleHostMute, IconKind::SpeakerOff, "被控静音", sw_host_mute),
                            (UiHitId::TogglePrivacy, IconKind::Shield, "隐私防窥", sw_privacy),
                            (UiHitId::ToggleClipboard, IconKind::Clipboard, "剪贴板同步", sw_clip),
                            (UiHitId::ToggleViewMode, IconKind::Eye, "仅观看", sw_view_only),
                        ];
                        draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + row_h * rows.len() as f32), 10.0 * s, body_a, false, s);
                        for (i, (id, ic, lbl, sw_p)) in rows.iter().enumerate() {
                            let ry = y + i as f32 * row_h;
                            let rrc = d2d_rect(bl, ry, br, ry + row_h);
                            if hovered_now == *id { fill_rrect(rt, brush, rrc, 9.5 * s, c_hov); }
                            draw_vector_icon(factory, rt, brush, st_ref, *ic, bl + 18.0 * s, ry + row_h * 0.5, 14.5 * s, t_sec);
                            draw_text(rt, brush, &fonts.body, lbl, d2d_rect(bl + 36.0 * s, ry, br - 58.0 * s, ry + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            draw_toggle_switch(rt, brush, switch_rect(br, ry, row_h), *sw_p, body_a, s);
                            if i < rows.len() - 1 {
                                brush.SetColor(&d_col);
                                rt.DrawLine(d2d_pt(bl + 36.0 * s, ry + row_h), d2d_pt(br - 12.0 * s, ry + row_h), brush, 0.8 * s, None);
                            }
                            push_hit(rrc, *id);
                        }
                        y += row_h * rows.len() as f32 + 10.0 * s;

                        let wp_meta = qlink_advanced::privacy_wallpapers::wallpaper_meta(&ui.privacy_wallpaper);
                        {
                            let wp_nav_rc = d2d_rect(bl, y, br, y + row_h);
                            draw_glass_card(rt, brush, wp_nav_rc, 10.0 * s, body_a, hovered_now == UiHitId::ToggleSecurityWallpaperView, s);
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Shield, bl + 18.0 * s, y + row_h * 0.5, 14.5 * s, acc);
                            draw_text(rt, brush, &fonts.body, "隐私壁纸", d2d_rect(bl + 36.0 * s, y, bl + 150.0 * s, y + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            draw_text(rt, brush, &fonts.sub, wp_meta.label, d2d_rect(bl + 145.0 * s, y, br - 24.0 * s, y + row_h), acc, DWRITE_TEXT_ALIGNMENT_TRAILING);
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::ChevronRight, br - 13.0 * s, y + row_h * 0.5, 11.0 * s, t_sec);
                            push_hit(wp_nav_rc, UiHitId::ToggleSecurityWallpaperView);
                            y += row_h + 10.0 * s;
                        }
                        if ui.host_session_locked && ui.auto_unlock_configured {
                            let unlock_rc = d2d_rect(bl, y, br, y + 36.0 * s);
                            fill_rrect(rt, brush, unlock_rc, 10.0 * s, rgba(52, 199, 89, if hovered_now == UiHitId::UnlockHostNow { 0.32 } else { 0.20 } * body_a));
                            stroke_rrect(rt, brush, unlock_rc, 10.0 * s, rgba(52, 199, 89, 0.45 * body_a), 0.9 * s);
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Lock, bl + 18.0 * s, y + 18.0 * s, 14.5 * s, rgba(72, 214, 108, body_a));
                            draw_text(rt, brush, &fonts.body_bold, "解锁远端", d2d_rect(bl + 36.0 * s, y, br - 12.0 * s, y + 36.0 * s), rgba(72, 214, 108, body_a), DWRITE_TEXT_ALIGNMENT_LEADING);
                            push_hit(unlock_rc, UiHitId::UnlockHostNow);
                            y += 44.0 * s;
                        }
                        {
                            let lock_rc = d2d_rect(bl, y, br, y + 36.0 * s);
                            draw_glass_card(rt, brush, lock_rc, 10.0 * s, body_a, hovered_now == UiHitId::LockWorkstation, s);
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::Lock, bl + 18.0 * s, y + 18.0 * s, 14.5 * s, rgba(255, 159, 10, body_a));
                            draw_text(rt, brush, &fonts.body, "锁定远端", d2d_rect(bl + 36.0 * s, y, br - 12.0 * s, y + 36.0 * s), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            push_hit(lock_rc, UiHitId::LockWorkstation);
                        }
                    } else {
                        let cur_wp = qlink_advanced::privacy_wallpapers::normalize_wallpaper_id(&ui.privacy_wallpaper);
                        let cur_meta = qlink_advanced::privacy_wallpapers::wallpaper_meta(cur_wp);
                        let back_bar = d2d_rect(bl, y, br, y + 32.0 * s);
                        draw_glass_card(rt, brush, back_bar, 9.5 * s, body_a, hovered_now == UiHitId::ToggleSecurityWallpaperView, s);
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::ChevronLeft, bl + 14.0 * s, y + 16.0 * s, 11.0 * s, acc);
                        draw_text(rt, brush, &fonts.body_bold, "返回", d2d_rect(bl + 24.0 * s, y, bl + 120.0 * s, y + 32.0 * s), acc, DWRITE_TEXT_ALIGNMENT_LEADING);
                        draw_text(rt, brush, &fonts.sub, cur_meta.label, d2d_rect(bl + 120.0 * s, y, br - 12.0 * s, y + 32.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_TRAILING);
                        push_hit(back_bar, UiHitId::ToggleSecurityWallpaperView);
                        y += 40.0 * s;

                        let grid_top = y;
                        let grid_bottom = bottom_limit;
                        if grid_bottom > grid_top + 8.0 * s {
                        let view_h = grid_bottom - grid_top;
                        let grid_vp = d2d_rect(bl, grid_top, br, grid_bottom);
                        next_scroll_vp = grid_vp;

                        let col_gap = 8.0 * s;
                        let row_gap = 8.0 * s;
                        let sb_track_w = 5.0 * s;
                        let grid_w = (bw_in - sb_track_w - 3.0 * s).max(120.0 * s);
                        let card_w = (grid_w - col_gap) * 0.5;
                        let thumb_pad = 4.0 * s;
                        let thumb_w = (card_w - thumb_pad * 2.0).max(40.0 * s);
                        let thumb_h = thumb_w * 9.0 / 16.0;
                        let lbl_h = 22.0 * s;
                        let card_h = thumb_pad + thumb_h + lbl_h;
                        let row_count = (qlink_advanced::privacy_wallpapers::PRIVACY_WALLPAPERS.len() + 1) / 2;
                        let content_h = if row_count > 0 { row_count as f32 * card_h + (row_count - 1) as f32 * row_gap } else { 0.0 };
                        let max_scroll = (content_h - view_h).max(0.0);
                        next_max_scroll = max_scroll;
                        let scroll_y = cur_scroll_y.clamp(0.0, max_scroll);

                        rt.PushAxisAlignedClip(&grid_vp, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        for (idx, item) in qlink_advanced::privacy_wallpapers::PRIVACY_WALLPAPERS.iter().enumerate() {
                            let row_i = idx / 2;
                            let col_i = idx % 2;
                            let cx0 = bl + col_i as f32 * (card_w + col_gap);
                            let cy0 = grid_top + row_i as f32 * (card_h + row_gap) - scroll_y;
                            let card_rc = d2d_rect(cx0, cy0, cx0 + card_w, cy0 + card_h);
                            if card_rc.bottom < grid_top || card_rc.top > grid_bottom { continue; }
                            let hit_id = UiHitId::SelectPrivacyWallpaper(idx);
                            let sel = item.id == cur_wp;
                            let hov = hovered_now == hit_id;
                            if sel {
                                fill_rrect(rt, brush, card_rc, 10.0 * s, rgba(10, 132, 255, if hov { 0.34 } else { 0.22 } * body_a));
                                stroke_rrect(rt, brush, card_rc, 10.0 * s, rgba(10, 132, 255, 0.72 * body_a), 1.0 * s);
                            } else {
                                draw_glass_card(rt, brush, card_rc, 10.0 * s, body_a, hov, s);
                            }
                            let thumb_rc = d2d_rect(cx0 + thumb_pad, cy0 + thumb_pad, cx0 + card_w - thumb_pad, cy0 + thumb_pad + thumb_h);
                            if let Some(Some(bmp)) = wp_thumbs.get(idx) {
                                rt.DrawBitmap(bmp, Some(&thumb_rc), body_a, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                            } else {
                                fill_rrect(rt, brush, thumb_rc, 6.0 * s, rgba(8, 10, 16, body_a));
                                draw_vector_icon(factory, rt, brush, st_ref, IconKind::Lock, (thumb_rc.left + thumb_rc.right) * 0.5, (thumb_rc.top + thumb_rc.bottom) * 0.5, 13.0 * s, rgba(164, 172, 188, 0.72 * body_a));
                            }
                            stroke_rrect(rt, brush, thumb_rc, 6.0 * s, if sel { rgba(10, 132, 255, 0.85 * body_a) } else { rgba(255, 255, 255, 0.12 * body_a) }, if sel { 1.3 * s } else { 0.8 * s });
                            if sel {
                                let chk_r = 7.0 * s;
                                let chk_x = thumb_rc.right - chk_r - 3.0 * s;
                                let chk_y = thumb_rc.top + chk_r + 3.0 * s;
                                brush.SetColor(&rgba(10, 132, 255, 0.96 * body_a));
                                rt.FillEllipse(&D2D1_ELLIPSE { point: d2d_pt(chk_x, chk_y), radiusX: chk_r, radiusY: chk_r }, brush);
                                draw_vector_icon(factory, rt, brush, st_ref, IconKind::Check, chk_x, chk_y, 7.0 * s, rgba(255, 255, 255, body_a));
                            }
                            draw_text(rt, brush, if sel { &fonts.body_bold } else { &fonts.tile }, item.label, d2d_rect(cx0 + 3.0 * s, thumb_rc.bottom + 1.0 * s, cx0 + card_w - 3.0 * s, card_rc.bottom - 1.0 * s), if sel { rgba(110, 188, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                            let hit_top = card_rc.top.max(grid_top);
                            let hit_bot = card_rc.bottom.min(grid_bottom);
                            if hit_bot > hit_top + 4.0 * s {
                                push_hit(d2d_rect(card_rc.left, hit_top, card_rc.right, hit_bot), hit_id);
                            }
                        }
                        rt.PopAxisAlignedClip();
                        if max_scroll > 1.0 {
                            let track_x = br - sb_track_w;
                            let thumb_bar_h = (view_h * (view_h / content_h)).clamp(24.0 * s, view_h * 0.85);
                            let bar_y = grid_top + (scroll_y / max_scroll) * (view_h - thumb_bar_h);
                            fill_rrect(rt, brush, d2d_rect(track_x + 1.0 * s, bar_y, br - 1.0 * s, bar_y + thumb_bar_h), 2.0 * s, rgba(255, 255, 255, 0.24 * body_a));
                        }
                        }
                    }
                }
                HubTab::Tools => {
                    let list_top = y;
                    let list_bottom = bottom_limit;
                    if list_bottom > list_top + 8.0 * s {
                    let view_h = list_bottom - list_top;
                    let vp = d2d_rect(bl, list_top, br, list_bottom);
                    next_scroll_vp = vp;

                    let sb_w = 5.0 * s;
                    let lr = br - sb_w - 3.0 * s;
                    let total_content_h = 3.0 * row_h + 30.0 * s + 5.0 * row_h + 30.0 * s + 9.0 * row_h + 10.0 * s;
                    let max_scroll = (total_content_h - view_h).max(0.0);
                    next_max_scroll = max_scroll;
                    let sy = cur_scroll_y.clamp(0.0, max_scroll);

                    rt.PushAxisAlignedClip(&vp, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    let mut cy = list_top - sy;

                    let periphs = [
                        (UiHitId::ToggleMic, IconKind::Mic, "麦克风", sw_mic, ui.mic_active),
                        (UiHitId::ToggleMouseLock, IconKind::MouseLock, "游戏锁鼠", sw_mouse_lock, mouse_locked_now),
                        (UiHitId::ToggleAnnotate, IconKind::Pen, "屏幕批注", sw_annotate, annotate_on),
                    ];
                    draw_glass_card(rt, brush, d2d_rect(bl, cy, lr, cy + row_h * periphs.len() as f32), 10.0 * s, body_a, false, s);
                    for (i, (id, ic, lbl, sw_p, on)) in periphs.iter().enumerate() {
                        let ry = cy + i as f32 * row_h;
                        let rrc = d2d_rect(bl, ry, lr, ry + row_h);
                        if rrc.bottom >= list_top && rrc.top <= list_bottom {
                            if hovered_now == *id { fill_rrect(rt, brush, rrc, 9.5 * s, c_hov); }
                            draw_vector_icon(factory, rt, brush, st_ref, *ic, bl + 18.0 * s, ry + row_h * 0.5, 14.5 * s, if *on { acc } else { t_sec });
                            draw_text(rt, brush, &fonts.body, lbl, d2d_rect(bl + 36.0 * s, ry, lr - 58.0 * s, ry + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            draw_toggle_switch(rt, brush, switch_rect(lr, ry, row_h), *sw_p, body_a, s);
                            let ht = rrc.top.max(list_top);
                            let hb = rrc.bottom.min(list_bottom);
                            if hb > ht + 4.0 * s { push_hit(d2d_rect(rrc.left, ht, rrc.right, hb), *id); }
                        }
                        if i < periphs.len() - 1 {
                            brush.SetColor(&d_col);
                            rt.DrawLine(d2d_pt(bl + 36.0 * s, ry + row_h), d2d_pt(lr - 12.0 * s, ry + row_h), brush, 0.8 * s, None);
                        }
                    }
                    cy += row_h * periphs.len() as f32 + 12.0 * s;

                    draw_text(rt, brush, &fonts.section, "快捷应用", d2d_rect(bl + 2.0 * s, cy, lr, cy + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    cy += 18.0 * s;
                    let apps = [
                        (UiHitId::OpenFiles, IconKind::Folder, "下载目录"),
                        (UiHitId::LaunchExplorer, IconKind::Folder, "资源管理器"),
                        (UiHitId::LaunchNotepad, IconKind::Clipboard, "记事本"),
                        (UiHitId::LaunchCalc, IconKind::Grid, "计算器"),
                        (UiHitId::LaunchSettings, IconKind::Displays, "系统设置"),
                    ];
                    draw_glass_card(rt, brush, d2d_rect(bl, cy, lr, cy + row_h * apps.len() as f32), 10.0 * s, body_a, false, s);
                    for (i, (id, ic, lbl)) in apps.iter().enumerate() {
                        let ry = cy + i as f32 * row_h;
                        let rrc = d2d_rect(bl, ry, lr, ry + row_h);
                        if rrc.bottom >= list_top && rrc.top <= list_bottom {
                            if hovered_now == *id { fill_rrect(rt, brush, rrc, 9.5 * s, c_hov); }
                            draw_vector_icon(factory, rt, brush, st_ref, *ic, bl + 18.0 * s, ry + row_h * 0.5, 14.5 * s, if i == 0 { acc } else { t_sec });
                            draw_text(rt, brush, &fonts.body, lbl, d2d_rect(bl + 36.0 * s, ry, lr - 24.0 * s, ry + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::ChevronRight, lr - 13.0 * s, ry + row_h * 0.5, 10.5 * s, t_sec);
                            let ht = rrc.top.max(list_top);
                            let hb = rrc.bottom.min(list_bottom);
                            if hb > ht + 4.0 * s { push_hit(d2d_rect(rrc.left, ht, rrc.right, hb), *id); }
                        }
                        if i < apps.len() - 1 {
                            brush.SetColor(&d_col);
                            rt.DrawLine(d2d_pt(bl + 36.0 * s, ry + row_h), d2d_pt(lr - 12.0 * s, ry + row_h), brush, 0.8 * s, None);
                        }
                    }
                    cy += row_h * apps.len() as f32 + 12.0 * s;

                    draw_text(rt, brush, &fonts.section, "系统与电源", d2d_rect(bl + 2.0 * s, cy, lr, cy + 15.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    cy += 18.0 * s;
                    let sys_acts = [
                        (UiHitId::LockWorkstation, IconKind::Lock, "锁定桌面", "Win+L"),
                        (UiHitId::TaskManager, IconKind::Sliders, "任务管理", "Ctrl+Shift+Esc"),
                        (UiHitId::SendCad, IconKind::Shield, "安全组合键", "Ctrl+Alt+Del"),
                        (UiHitId::ShowAllWindows, IconKind::Grid, "多任务", "Win+Tab"),
                        (UiHitId::ShowDesktop, IconKind::Desktop, "显示桌面", "Win+D"),
                        (UiHitId::SwitchWindow, IconKind::Displays, "切换窗口", "Alt+Tab"),
                        (UiHitId::UpdateHost, IconKind::Refresh, if pending_power == Some(UiHitId::UpdateHost) { "再次点击更新被控端" } else { "一键更新被控端" }, if pending_power == Some(UiHitId::UpdateHost) { "确认" } else { "自动重连" }),
                        (UiHitId::RebootHost, IconKind::Refresh, if pending_power == Some(UiHitId::RebootHost) { "再次点击重启" } else { "重启电脑" }, if pending_power == Some(UiHitId::RebootHost) { "确认" } else { "" }),
                        (UiHitId::ShutdownHost, IconKind::Power, if pending_power == Some(UiHitId::ShutdownHost) { "再次点击关机" } else { "关机" }, if pending_power == Some(UiHitId::ShutdownHost) { "确认" } else { "" }),
                    ];
                    draw_glass_card(rt, brush, d2d_rect(bl, cy, lr, cy + row_h * sys_acts.len() as f32), 10.0 * s, body_a, false, s);
                    for (i, (id, ic, lbl, hint)) in sys_acts.iter().enumerate() {
                        let ry = cy + i as f32 * row_h;
                        let rrc = d2d_rect(bl, ry, lr, ry + row_h);
                        let armed = pending_power == Some(*id);
                        if rrc.bottom >= list_top && rrc.top <= list_bottom {
                            if armed { fill_rrect(rt, brush, rrc, 9.5 * s, rgba(215, 48, 48, 0.34 * body_a)); }
                            else if hovered_now == *id { fill_rrect(rt, brush, rrc, 9.5 * s, c_hov); }
                            let ic_col = if armed || *id == UiHitId::ShutdownHost { rgba(255, 86, 82, 0.98 * body_a) } else { t_sec };
                            draw_vector_icon(factory, rt, brush, st_ref, *ic, bl + 18.0 * s, ry + row_h * 0.5, 14.5 * s, ic_col);
                            draw_text(rt, brush, if armed { &fonts.body_bold } else { &fonts.body }, lbl, d2d_rect(bl + 36.0 * s, ry, lr - 96.0 * s, ry + row_h), if armed { rgba(255, 130, 120, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_LEADING);
                            if !hint.is_empty() {
                                draw_text(rt, brush, &fonts.sub, hint, d2d_rect(lr - 102.0 * s, ry, lr - 12.0 * s, ry + row_h), if armed { rgba(255, 130, 120, 0.96 * body_a) } else { t_sec }, DWRITE_TEXT_ALIGNMENT_TRAILING);
                            }
                            let ht = rrc.top.max(list_top);
                            let hb = rrc.bottom.min(list_bottom);
                            if hb > ht + 4.0 * s { push_hit(d2d_rect(rrc.left, ht, rrc.right, hb), *id); }
                        }
                        if i < sys_acts.len() - 1 {
                            brush.SetColor(&d_col);
                            rt.DrawLine(d2d_pt(bl + 36.0 * s, ry + row_h), d2d_pt(lr - 12.0 * s, ry + row_h), brush, 0.8 * s, None);
                        }
                    }
                    rt.PopAxisAlignedClip();
                    if max_scroll > 1.0 {
                        let track_x = br - sb_w;
                        let thumb_h = (view_h * (view_h / total_content_h)).clamp(24.0 * s, view_h * 0.85);
                        let bar_y = list_top + (sy / max_scroll) * (view_h - thumb_h);
                        fill_rrect(rt, brush, d2d_rect(track_x + 1.0 * s, bar_y, br - 1.0 * s, bar_y + thumb_h), 2.0 * s, rgba(255, 255, 255, 0.24 * body_a));
                    }
                    }
                }
                HubTab::Network => {
                    let enc_tag = if ui.host_encoder.is_empty() { "硬编".to_string() } else { ui.host_encoder.clone() };
                    let pipe_label = if nv12_shader {
                        format!("{} · NV12", enc_tag)
                    } else if dxgi_zc {
                        format!("{} · DXGI", enc_tag)
                    } else {
                        format!("{} · D2D", enc_tag)
                    };
                    let kvs = [
                        ("线路", if ui.route_label.is_empty() { "直连".into() } else { ui.route_label.clone() }),
                        ("管线", pipe_label),
                        ("RTT / 帧延迟", format!("{:.1} / {:.1} ms", ui.rtt_ms, ui.frame_delay_ms)),
                        ("采集 / 编码 / 网络", format!("{:.1} / {:.1} / {:.1} ms", ui.cap_p50_ms, ui.enc_p50_ms, ui.net_fec_p50_ms)),
                        ("解码 / 呈现", format!("{:.1} / {:.1} ms", ui.dec_p50_ms, ui.present_p50_ms)),
                        ("光标", if ui.mouse_locked { "游戏锁鼠".into() } else if ui.hw_cursor_active { "硬件光标".into() } else { "软件光标".into() }),
                        ("丢包 / FEC", format!("{:.1}% · {}", ui.loss_pct, ui.fec_frames)),
                        ("帧率 / 码率", format!("{:.0} FPS · {:.1} Mbps", ui.fps, ui.mbps)),
                        ("分辨率 / 流量", format!("{}×{} · {}", live_w, live_h, format_bytes_mb(ui.bytes_rx_total))),
                    ];
                    let kh = 31.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + kh * kvs.len() as f32), 10.0 * s, body_a, false, s);
                    for (i, (k, v)) in kvs.iter().enumerate() {
                        let ry = y + i as f32 * kh;
                        draw_text(rt, brush, &fonts.sub, k, d2d_rect(bl + 14.0 * s, ry, bl + 126.0 * s, ry + kh), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                        draw_text(rt, brush, &fonts.body_bold, v, d2d_rect(bl + 120.0 * s, ry, br - 14.0 * s, ry + kh), t_pri, DWRITE_TEXT_ALIGNMENT_TRAILING);
                        if i < kvs.len() - 1 {
                            brush.SetColor(&d_col);
                            rt.DrawLine(d2d_pt(bl + 14.0 * s, ry + kh), d2d_pt(br - 14.0 * s, ry + kh), brush, 0.7 * s, None);
                        }
                    }
                    y += kh * kvs.len() as f32 + 12.0 * s;

                    {
                        draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + row_h * 2.0), 10.0 * s, body_a, false, s);
                        let r1 = d2d_rect(bl, y, br, y + row_h);
                        if hovered_now == UiHitId::ToggleRelayAssist { fill_rrect(rt, brush, r1, 9.5 * s, c_hov); }
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::Signal, bl + 18.0 * s, y + row_h * 0.5, 14.5 * s, if ui.relay_assist { acc } else { t_sec });
                        draw_text(rt, brush, &fonts.body, "中转辅助", d2d_rect(bl + 36.0 * s, y, br - 58.0 * s, y + row_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                        draw_toggle_switch(rt, brush, switch_rect(br, y, row_h), sw_relay, body_a, s);
                        push_hit(r1, UiHitId::ToggleRelayAssist);
                        brush.SetColor(&d_col);
                        rt.DrawLine(d2d_pt(bl + 36.0 * s, y + row_h), d2d_pt(br - 12.0 * s, y + row_h), brush, 0.8 * s, None);

                        let r2 = d2d_rect(bl, y + row_h, br, y + row_h * 2.0);
                        if hovered_now == UiHitId::ToggleNetHud { fill_rrect(rt, brush, r2, 9.5 * s, c_hov); }
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::Displays, bl + 18.0 * s, y + row_h * 1.5, 14.5 * s, if ui.show_net_hud { acc } else { t_sec });
                        draw_text(rt, brush, &fonts.body, "左上角网络浮窗", d2d_rect(bl + 36.0 * s, y + row_h, br - 58.0 * s, y + row_h * 2.0), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                        draw_toggle_switch(rt, brush, switch_rect(br, y + row_h, row_h), sw_net_hud, body_a, s);
                        push_hit(r2, UiHitId::ToggleNetHud);
                    }
                }
                HubTab::Layout => {
                    draw_text(rt, brush, &fonts.section, "形态", d2d_rect(bl + 2.0 * s, y, br, y + 14.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 17.0 * s;
                    let seg_h = 31.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + seg_h), 10.0 * s, body_a, false, s);
                    let mode_opts = [
                        (UiHitId::SetBarMode(BarMode::TopBar), "顶部横条", mode_now == BarMode::TopBar),
                        (UiHitId::SetSideRail(SideEdge::Left), "左侧栏", mode_now == BarMode::SideRail && side_edge == SideEdge::Left),
                        (UiHitId::SetSideRail(SideEdge::Right), "右侧栏", mode_now == BarMode::SideRail && side_edge == SideEdge::Right),
                        (UiHitId::SetBarMode(BarMode::FloatingBall), "悬浮球", mode_now == BarMode::FloatingBall),
                    ];
                    let mw = (bw_in - 6.0 * s) / 4.0;
                    for (i, (id, lbl, sel)) in mode_opts.iter().enumerate() {
                        let x0 = bl + 3.0 * s + i as f32 * mw;
                        let mrc = d2d_rect(x0, y + 3.0 * s, x0 + mw, y + seg_h - 3.0 * s);
                        if *sel { draw_active_pill(mrc, 8.0 * s, body_a); }
                        else if hovered_now == *id { fill_rrect(rt, brush, mrc, 8.0 * s, c_hov); }
                        draw_text(rt, brush, if *sel { &fonts.body_bold } else { &fonts.sub }, lbl, mrc, if *sel { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        push_hit(mrc, *id);
                    }
                    y += seg_h + 7.0 * s;

                    if mode_now == BarMode::TopBar {
                        draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + seg_h), 10.0 * s, body_a, false, s);
                        let aligns = [
                            (UiHitId::SetTopBarAlign(TopBarAlign::Left), "靠左", ov.cfg.topbar_align == TopBarAlign::Left),
                            (UiHitId::SetTopBarAlign(TopBarAlign::Center), "居中", ov.cfg.topbar_align == TopBarAlign::Center),
                            (UiHitId::SetTopBarAlign(TopBarAlign::Right), "靠右", ov.cfg.topbar_align == TopBarAlign::Right),
                            (UiHitId::SetTopBarAlign(TopBarAlign::Custom), "自定义", ov.cfg.topbar_align == TopBarAlign::Custom),
                        ];
                        let aw = (bw_in - 6.0 * s) / 4.0;
                        for (i, (id, lbl, sel)) in aligns.iter().enumerate() {
                            let x0 = bl + 3.0 * s + i as f32 * aw;
                            let arc = d2d_rect(x0, y + 3.0 * s, x0 + aw, y + seg_h - 3.0 * s);
                            if *sel { draw_active_pill(arc, 8.0 * s, body_a); }
                            else if hovered_now == *id { fill_rrect(rt, brush, arc, 8.0 * s, c_hov); }
                            draw_text(rt, brush, if *sel { &fonts.body_bold } else { &fonts.sub }, lbl, arc, if *sel { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                            push_hit(arc, *id);
                        }
                        y += seg_h + 7.0 * s;
                    }

                    if mode_now != BarMode::FloatingBall {
                        let pin_h = 34.0 * s;
                        let pin_rc = d2d_rect(bl, y, br, y + pin_h);
                        draw_glass_card(rt, brush, pin_rc, 10.0 * s, body_a, hovered_now == UiHitId::TopbarTogglePin, s);
                        draw_vector_icon(factory, rt, brush, st_ref, IconKind::Pin, bl + 18.0 * s, y + pin_h * 0.5, 13.5 * s, t_sec);
                        draw_text(rt, brush, &fonts.body, "自动隐藏", d2d_rect(bl + 36.0 * s, y, br - 58.0 * s, y + pin_h), t_pri, DWRITE_TEXT_ALIGNMENT_LEADING);
                        draw_toggle_switch(rt, brush, switch_rect(br, y, pin_h), sw_autohide, body_a, s);
                        push_hit(pin_rc, UiHitId::TopbarTogglePin);
                        y += pin_h + 8.0 * s;
                    } else {
                        let info_rc = d2d_rect(bl, y, br, y + 28.0 * s);
                        fill_rrect(rt, brush, info_rc, 9.0 * s, rgba(10, 132, 255, 0.14 * body_a));
                        stroke_rrect(rt, brush, info_rc, 9.0 * s, rgba(10, 132, 255, 0.30 * body_a), 0.85 * s);
                        draw_text(rt, brush, &fonts.sub, "拖动贴边 · 闲置半藏", info_rc, rgba(164, 212, 255, 0.95 * body_a), DWRITE_TEXT_ALIGNMENT_CENTER);
                        y += 35.0 * s;
                    }

                    draw_text(rt, brush, &fonts.section, "预设", d2d_rect(bl + 2.0 * s, y, br, y + 14.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 17.0 * s;
                    draw_glass_card(rt, brush, d2d_rect(bl, y, br, y + seg_h), 10.0 * s, body_a, false, s);
                    let active_preset = ov.cfg.active_preset();
                    let presets = [
                        (ToolbarPreset::Standard, "标准"),
                        (ToolbarPreset::Minimal, "极简"),
                        (ToolbarPreset::Gaming, "游戏"),
                        (ToolbarPreset::Office, "办公"),
                    ];
                    let prw = (bw_in - 6.0 * s) / 4.0;
                    for (i, (p, lbl)) in presets.iter().enumerate() {
                        let x0 = bl + 3.0 * s + i as f32 * prw;
                        let prc = d2d_rect(x0, y + 3.0 * s, x0 + prw, y + seg_h - 3.0 * s);
                        let sel = active_preset == Some(*p);
                        let id = UiHitId::ApplyPreset(*p);
                        if sel { draw_active_pill(prc, 8.0 * s, body_a); }
                        else if hovered_now == id { fill_rrect(rt, brush, prc, 8.0 * s, c_hov); }
                        draw_text(rt, brush, if sel { &fonts.body_bold } else { &fonts.sub }, lbl, prc, if sel { rgba(255, 255, 255, body_a) } else { t_pri }, DWRITE_TEXT_ALIGNMENT_CENTER);
                        push_hit(prc, id);
                    }
                    y += seg_h + 9.0 * s;

                    draw_text(rt, brush, &fonts.section, "自定义功能", d2d_rect(bl + 2.0 * s, y, br, y + 14.0 * s), t_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
                    y += 17.0 * s;

                    let list_top = y;
                    let list_bottom = bottom_limit;
                    if list_bottom > list_top + 8.0 * s {
                    let view_h = list_bottom - list_top;
                    let vp = d2d_rect(bl, list_top, br, list_bottom);
                    next_scroll_vp = vp;

                    let item_row_h = 34.0 * s;
                    let sb_w = 5.0 * s;
                    let lr = br - sb_w - 3.0 * s;
                    let entries = ov.cfg.items.clone();
                    let item_sw_progs: Vec<f32> = entries
                        .iter()
                        .map(|e| {
                            let k = 100 + ToolbarItemId::ALL.iter().position(|x| *x == e.id).unwrap_or(0) as u32;
                            ov.switch_progress(k, e.enabled)
                        })
                        .collect();
                    let content_h = entries.len() as f32 * item_row_h;
                    let max_scroll = (content_h - view_h).max(0.0);
                    next_max_scroll = max_scroll;
                    let sy = cur_scroll_y.clamp(0.0, max_scroll);

                    rt.PushAxisAlignedClip(&vp, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    draw_glass_card(rt, brush, d2d_rect(bl, list_top - sy, lr, list_top - sy + content_h), 10.0 * s, body_a, false, s);
                    for (idx, entry) in entries.iter().enumerate() {
                        let ry = list_top + idx as f32 * item_row_h - sy;
                        let rrc = d2d_rect(bl, ry, lr, ry + item_row_h);
                        if rrc.bottom < list_top || rrc.top > list_bottom { continue; }
                        let (_, ic, _, _) = direct_item_meta(entry.id, ui, is_fs, annotate_on, mouse_locked_now, vsync_on, scale_fill_now, pinned_now);
                        let tog_id = UiHitId::ToggleToolbarItem(entry.id);
                        let up_id = UiHitId::MoveToolbarItemUp(entry.id);
                        let dn_id = UiHitId::MoveToolbarItemDown(entry.id);

                        let sw_rc = switch_rect(lr, ry, item_row_h);
                        let dn_rc = d2d_rect(sw_rc.left - 24.0 * s, ry + 5.0 * s, sw_rc.left - 4.0 * s, ry + item_row_h - 5.0 * s);
                        let up_rc = d2d_rect(dn_rc.left - 22.0 * s, ry + 5.0 * s, dn_rc.left - 2.0 * s, ry + item_row_h - 5.0 * s);
                        let row_hit_rc = d2d_rect(bl, ry, up_rc.left - 4.0 * s, ry + item_row_h);

                        if hovered_now == tog_id {
                            fill_rrect(rt, brush, rrc, 8.5 * s, c_hov);
                        }
                        draw_vector_icon(factory, rt, brush, st_ref, ic, bl + 17.0 * s, ry + item_row_h * 0.5, 13.5 * s, if entry.enabled { acc } else { t_sec });
                        draw_text(rt, brush, &fonts.body, entry.id.label(), d2d_rect(bl + 34.0 * s, ry, up_rc.left - 44.0 * s, ry + item_row_h), if entry.enabled { t_pri } else { t_sec }, DWRITE_TEXT_ALIGNMENT_LEADING);
                        if entry.id == ToolbarItemId::NetStats && ui.show_net_hud {
                            draw_text(rt, brush, &fonts.tile, "左上角", d2d_rect(up_rc.left - 46.0 * s, ry, up_rc.left - 4.0 * s, ry + item_row_h), acc, DWRITE_TEXT_ALIGNMENT_TRAILING);
                        }

                        if idx > 0 {
                            if hovered_now == up_id { fill_rrect(rt, brush, up_rc, 6.5 * s, rgba(255, 255, 255, 0.13 * body_a)); }
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::UpArrow, (up_rc.left + up_rc.right) * 0.5, (up_rc.top + up_rc.bottom) * 0.5, 10.0 * s, if hovered_now == up_id { t_pri } else { t_sec });
                        }
                        if idx + 1 < entries.len() {
                            if hovered_now == dn_id { fill_rrect(rt, brush, dn_rc, 6.5 * s, rgba(255, 255, 255, 0.13 * body_a)); }
                            draw_vector_icon(factory, rt, brush, st_ref, IconKind::DownArrow, (dn_rc.left + dn_rc.right) * 0.5, (dn_rc.top + dn_rc.bottom) * 0.5, 10.0 * s, if hovered_now == dn_id { t_pri } else { t_sec });
                        }
                        draw_toggle_switch(rt, brush, sw_rc, item_sw_progs[idx], body_a, s);

                        if idx + 1 < entries.len() {
                            brush.SetColor(&d_col);
                            rt.DrawLine(d2d_pt(bl + 34.0 * s, ry + item_row_h), d2d_pt(lr - 10.0 * s, ry + item_row_h), brush, 0.7 * s, None);
                        }
                        let clip_t = body_top.max(list_top);
                        let clip_b = bottom_limit.min(list_bottom);
                        push_clipped_hit(&mut ov.hit_boxes, is_open_logical, clip_t, clip_b, s, row_hit_rc, tog_id);
                        push_clipped_hit(
                            &mut ov.hit_boxes,
                            is_open_logical,
                            clip_t,
                            clip_b,
                            s,
                            d2d_rect(sw_rc.left - 2.0 * s, rrc.top, lr, rrc.bottom),
                            tog_id,
                        );
                        if idx > 0 {
                            push_clipped_hit(
                                &mut ov.hit_boxes,
                                is_open_logical,
                                clip_t,
                                clip_b,
                                s,
                                d2d_rect(up_rc.left, rrc.top, up_rc.right, rrc.bottom),
                                up_id,
                            );
                        }
                        if idx + 1 < entries.len() {
                            push_clipped_hit(
                                &mut ov.hit_boxes,
                                is_open_logical,
                                clip_t,
                                clip_b,
                                s,
                                d2d_rect(dn_rc.left, rrc.top, dn_rc.right, rrc.bottom),
                                dn_id,
                            );
                        }
                    }
                    rt.PopAxisAlignedClip();
                    if max_scroll > 1.0 {
                        let track_x = br - sb_w;
                        let thumb_h = (view_h * (view_h / content_h)).clamp(24.0 * s, view_h * 0.85);
                        let bar_y = list_top + (sy / max_scroll) * (view_h - thumb_h);
                        fill_rrect(rt, brush, d2d_rect(track_x + 1.0 * s, bar_y, br - 1.0 * s, bar_y + thumb_h), 2.0 * s, rgba(255, 255, 255, 0.24 * body_a));
                    }
                    }
                }
            }
            if uses_body_scroll {
                rt.PopAxisAlignedClip();
                if body_has_sb {
                    let track_x = in_r - body_sb_w;
                    let thumb_h = (body_view_h * (body_view_h / body_content_h.max(1.0)))
                        .clamp(24.0 * s, body_view_h * 0.85);
                    let bar_y = body_top + (body_scroll_y / body_max_scroll) * (body_view_h - thumb_h);
                    fill_rrect(
                        rt,
                        brush,
                        d2d_rect(track_x + 1.0 * s, bar_y, in_r - 1.0 * s, bar_y + thumb_h),
                        2.0 * s,
                        rgba(255, 255, 255, 0.24 * body_a),
                    );
                }
            }
            rt.PopAxisAlignedClip();
        }
    }

    ov.scroll_viewport = next_scroll_vp;
    ov.max_scroll = next_max_scroll;
    ov.scroll_y = ov.scroll_y.clamp(0.0, next_max_scroll);
}
