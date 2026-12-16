use crate::text_system::LineLayoutIndex;
use crate::window::frame_records::FrameRecordId;
use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, EntityId, GlobalElementId, Pixels, Size,
    TextStyle, Window,
};
use gpui_util::collections::FxHashSet;
use std::{mem, ops::Range};

struct ViewRecording {
    record: FrameRecordId,
    prepaint_layouts: (u64, Range<LineLayoutIndex>),
    paint_layouts: (u64, Range<LineLayoutIndex>),
    cache_key: ViewCacheKey,
    /// Reads from both phases, restored during prepaint replay so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
}

struct ViewCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    rem_size: Pixels,
    opacity: f32,
}

impl ViewCacheKey {
    /// Compare opacity by bits so that a NaN opacity still matches itself.
    fn matches(&self, other: &Self) -> bool {
        let Self {
            bounds,
            content_mask,
            text_style,
            rem_size,
            opacity,
        } = self;
        *bounds == other.bounds
            && *content_mask == other.content_mask
            && *text_style == other.text_style
            && *rem_size == other.rem_size
            && opacity.to_bits() == other.opacity.to_bits()
    }
}

impl Window {
    #[inline(never)]
    pub(crate) fn prepaint_view(
        &mut self,
        entity_id: EntityId,
        global_id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
        render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
    ) -> Option<AnyElement> {
        self.set_view_id(entity_id);
        self.with_rendered_view(entity_id, |window| {
            if let Some(mut element) = element.take() {
                element.prepaint(window, cx);
                return Some(element);
            }

            window.with_element_state::<ViewRecording, _>(
                global_id.unwrap(),
                |recording, window| {
                    let cache_key = ViewCacheKey {
                        bounds,
                        content_mask: window.content_mask(),
                        text_style: window.text_style(),
                        rem_size: window.rem_size(),
                        opacity: window.element_opacity(),
                    };

                    if let Some(mut recording) = recording
                        && window.rendered_frame.records.is_reusable(recording.record)
                        && recording.cache_key.matches(&cache_key)
                        && !window.dirty_views.contains(&entity_id)
                        && !window.refreshing
                    {
                        window.reuse_prepaint_record(
                            recording.record,
                            &mut recording.prepaint_layouts,
                        );
                        cx.replay_accessed_entities(&recording.accessed_entities);
                        return (None, recording);
                    }

                    let layout_start = window.text_system.layout_index();
                    let (record, (element, accessed_entities)) =
                        window.with_view_refresh(|window| {
                            window.record_prepaint(|window| {
                                cx.detect_accessed_entities(|cx| {
                                    let mut element = render(window, cx);
                                    element.layout_as_root(
                                        Size::<AvailableSpace>::from(bounds.size),
                                        window,
                                        cx,
                                    );
                                    element.prepaint_at(bounds.origin, window, cx);
                                    element
                                })
                            })
                        });
                    let prepaint_layouts = (
                        window.rendered_frame.records.generation(),
                        layout_start..window.text_system.layout_index(),
                    );

                    (
                        Some(element),
                        ViewRecording {
                            record,
                            prepaint_layouts,
                            paint_layouts: (
                                0,
                                LineLayoutIndex::default()..LineLayoutIndex::default(),
                            ),
                            cache_key,
                            accessed_entities,
                        },
                    )
                },
            )
        })
    }

    #[inline(never)]
    pub(crate) fn paint_view(
        &mut self,
        entity_id: EntityId,
        cached: bool,
        global_id: Option<&GlobalElementId>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
    ) {
        self.with_rendered_view(entity_id, |window| {
            if window.is_inspector_picking(cx) || !cached {
                element.as_mut().unwrap().paint(window, cx);
                return;
            }

            window.with_element_state::<ViewRecording, _>(
                global_id.unwrap(),
                |recording, window| {
                    let mut recording = recording.unwrap();
                    let opacity = window.element_opacity();

                    // Hover and drag-over styles use the current frame's hit test, which isn't
                    // known until prepaint finishes. Keep the opacity that actually produced the
                    // output and schedule a correction if replay used a different opacity.
                    if let Some(element) = element {
                        let layout_start = window.text_system.layout_index();
                        let accessed_entities = window.with_view_refresh(|window| {
                            window.record_paint(recording.record, |window| {
                                let ((), accessed_entities) =
                                    cx.detect_accessed_entities(|cx| element.paint(window, cx));
                                accessed_entities
                            })
                        });
                        recording.accessed_entities.extend(accessed_entities);
                        recording.paint_layouts = (
                            window.rendered_frame.records.generation(),
                            layout_start..window.text_system.layout_index(),
                        );
                        recording.cache_key.opacity = opacity;
                    } else {
                        window.reuse_paint_record(recording.record, &mut recording.paint_layouts);
                        if recording.cache_key.opacity.to_bits() != opacity.to_bits() {
                            window.request_animation_frame();
                        }
                    }
                    ((), recording)
                },
            );
        });
    }

    #[inline]
    fn with_view_refresh<R>(&mut self, draw: impl FnOnce(&mut Self) -> R) -> R {
        let refreshing = mem::replace(&mut self.refreshing, true);
        let result = draw(self);
        self.refreshing = refreshing;
        result
    }
}
