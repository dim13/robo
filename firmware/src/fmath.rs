//! Floating-point maths that works without `std` (the firmware used a soft-float runtime).

pub fn sqrt(x: f64) -> f64 {
    libm::sqrt(x)
}
pub fn sin(x: f64) -> f64 {
    libm::sin(x)
}
pub fn cos(x: f64) -> f64 {
    libm::cos(x)
}
pub fn tan(x: f64) -> f64 {
    libm::tan(x)
}
pub fn atan(x: f64) -> f64 {
    libm::atan(x)
}
pub fn atan2(y: f64, x: f64) -> f64 {
    libm::atan2(y, x)
}
pub fn floor(x: f64) -> f64 {
    libm::floor(x)
}
pub fn ceil(x: f64) -> f64 {
    libm::ceil(x)
}
pub fn fabs(x: f64) -> f64 {
    libm::fabs(x)
}
pub fn sinf(x: f32) -> f32 {
    libm::sinf(x)
}
pub fn cosf(x: f32) -> f32 {
    libm::cosf(x)
}
pub fn sqrtf(x: f32) -> f32 {
    libm::sqrtf(x)
}

/// Round half away from zero to `i32`, as the firmware's double-to-long helper `dround` does.
pub fn dround(v: f64) -> i32 {
    if v < 0.0 {
        (v - 0.5) as i32
    } else {
        (v + 0.5) as i32
    }
}
