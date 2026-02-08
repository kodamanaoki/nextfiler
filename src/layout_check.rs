fn calculate_layout(
    width: i32,
    show_tree_view: bool,
    tree_splitter_pos: f32,
    splitter_pos: f32,
) -> (i32, i32) {
    let top_margin = 2;
    let side_margin = 2;
    // ...
    // Copying logic from main_window_layout.rs

    let tree_width = if show_tree_view {
        (width as f32 * tree_splitter_pos) as i32
    } else {
        0
    };

    let gap = 2;
    let content_x = tree_width + gap;
    let content_width = if width > content_x {
        width - content_x
    } else {
        0
    };

    let split_x_rel = (splitter_pos * content_width as f32) as i32;

    // Left Pane Width
    let left_width = split_x_rel - gap;

    // Right Pane Width
    let right_width = content_width - split_x_rel - gap;

    (left_width, right_width)
}

fn main() {
    let width = 1000;
    let show_tree_view = true;
    let tree_splitter_pos = 0.25;
    let splitter_pos = 0.5;

    let (l, r) = calculate_layout(width, show_tree_view, tree_splitter_pos, splitter_pos);
    println!(
        "Width: {}, Tree: {}, Split: {}",
        width, show_tree_view, splitter_pos
    );
    println!("Left: {}, Right: {}", l, r);

    if (l - r).abs() > 1 {
        println!("UNEQUAL!");
    } else {
        println!("EQUAL");
    }
}
