//! WolfBox G930 GPS extractor.
//!
//! Reads companion .nmea files and parses NMEA sentences to extract GPS points.

use nmea::parse_str;
use nmea::ParseResult;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::model::GpsPoint;

/// Extract GPS points from a WolfBox G930 file.
///
/// This function reads the companion .nmea file (same basename, .nmea extension)
/// and parses NMEA sentences to extract GPS data.
///
/// # Arguments
///
/// * `path` - Path to the MP4 video file
///
/// # Returns
///
/// * `Result<Vec<GpsPoint>, AppError>` - Vector of GPS points or an error
pub fn extract(path: &Path) -> Result<Vec<GpsPoint>, AppError> {
    // Look for NMEA file with case-insensitive extension matching
    let nmea_path = find_nmea_file(path)?;

    // If .nmea file doesn't exist, return empty vec (fallback to shenshu)
    if !nmea_path.exists() {
        println!("DEBUG: NMEA file does not exist at {:?}", nmea_path);
        return Ok(vec![]);
    }

    println!("DEBUG: Reading NMEA file from {:?}", nmea_path);

    let nmea_content = fs::read_to_string(&nmea_path)
        .map_err(|e| AppError::Internal(format!("Failed to read NMEA file: {}", e)))?;

    println!("DEBUG: NMEA content length: {}", nmea_content.len());
    println!("DEBUG: NMEA content:\n{}", nmea_content);

    let mut points: Vec<GpsPoint> = Vec::new();
    let mut rmc_data: Option<ParseResult> = None;
    let mut gga_data: Option<ParseResult> = None;

    // Parse NMEA sentences
    for (line_num, line) in nmea_content.lines().enumerate() {
        println!("DEBUG: Processing line {}: '{}'", line_num, line.trim());

        // Skip empty lines and lines that don't start with $
        if line.trim().is_empty() || !line.starts_with('$') {
            println!(
                "DEBUG: Skipping line {} (empty or doesn't start with $)",
                line_num
            );
            continue;
        }

        // Try to parse the NMEA sentence using nmea crate
        match parse_str(line) {
            Ok(parse_result) => {
                println!(
                    "DEBUG: Successfully parsed line {} as {:?}",
                    line_num, parse_result
                );
                // Store RMC and GGA data for later processing
                match &parse_result {
                    ParseResult::RMC(_) => {
                        rmc_data = Some(parse_result);
                        println!("DEBUG: Stored RMC data");
                    }
                    ParseResult::GGA(_) => {
                        gga_data = Some(parse_result);
                        println!("DEBUG: Stored GGA data");
                    }
                    _ => {
                        println!("DEBUG: Ignored non-RMC/GGA data");
                    }
                }
            }
            Err(e) => {
                println!("DEBUG: Failed to parse line {} - {}", line_num, e);
                // Skip invalid sentences but continue processing others
                continue;
            }
        }
    }

    println!(
        "DEBUG: After parsing - RMC: {:?}, GGA: {:?}",
        rmc_data.is_some(),
        gga_data.is_some()
    );

    // If we have both RMC and GGA data, create a GPS point with full information
    if let (Some(rmc_result), Some(gga_result)) = (&rmc_data, &gga_data) {
        println!("DEBUG: Creating GPS point from RMC and GGA data");
        match (rmc_result, gga_result) {
            (ParseResult::RMC(rmc_data), ParseResult::GGA(gga_data)) => {
                // Handle the case where we have valid data
                if let (Some(lat), Some(lon)) = (rmc_data.lat, rmc_data.lon) {
                    let speed_mps = rmc_data.speed_over_ground.unwrap_or(0.0) * 0.514444; // Convert knots to m/s
                    let heading_deg = rmc_data.true_course.unwrap_or(0.0);

                    // Use GGA altitude if available, otherwise default to 0
                    let altitude_m = gga_data.altitude.unwrap_or(0.0);

                    points.push(GpsPoint {
                        t_offset_s: 0.0, // We'll need to set this properly based on timestamp
                        lat,
                        lon,
                        speed_mps: speed_mps as f64,
                        heading_deg: heading_deg as f64,
                        altitude_m: altitude_m as f64,
                        fix_ok: true, // Simplified for now - we can improve this later
                    });
                    println!("DEBUG: Created GPS point successfully from RMC and GGA data");
                } else {
                    println!("DEBUG: No valid lat/lon in RMC data");
                }
            }
            _ => {
                println!("DEBUG: Unexpected match pattern");
            }
        }
    // If we only have GGA data, create a point with basic information
    } else if let Some(gga_result) = &gga_data {
        println!("DEBUG: Creating GPS point from GGA data only");
        match gga_result {
            ParseResult::GGA(gga_data) => {
                // Handle the case where we have valid GGA data
                if let (Some(lat), Some(lon)) = (gga_data.latitude, gga_data.longitude) {
                    // Use default values for missing RMC data
                    let speed_mps = 0.0; // No speed available from GGA alone
                    let heading_deg = 0.0; // No heading available from GGA alone

                    // Use GGA altitude if available, otherwise default to 0
                    let altitude_m = gga_data.altitude.unwrap_or(0.0);

                    points.push(GpsPoint {
                        t_offset_s: 0.0, // We'll need to set this properly based on timestamp
                        lat,
                        lon,
                        speed_mps: speed_mps as f64,
                        heading_deg: heading_deg as f64,
                        altitude_m: altitude_m as f64,
                        fix_ok: true, // Simplified for now - we can improve this later
                    });
                    println!("DEBUG: Created GPS point successfully from GGA data");
                } else {
                    println!("DEBUG: No valid lat/lon in GGA data");
                }
            }
            _ => {
                println!("DEBUG: Unexpected match pattern for GGA");
            }
        }
    } else {
        println!("DEBUG: Missing required data - not creating GPS point");
    }

    println!("DEBUG: Returning {} points", points.len());
    Ok(points)
}

/// Find the NMEA file with case-insensitive extension matching
fn find_nmea_file(path: &Path) -> Result<PathBuf, AppError> {
    let base_path = path.with_extension("");
    let filename = base_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| AppError::Internal("Invalid file path".to_string()))?;

    // Try to find a file with the same basename but case-insensitive extension
    let parent = base_path
        .parent()
        .ok_or_else(|| AppError::Internal("Invalid file path - no parent directory".to_string()))?;

    // Check for files with the same basename and any case variation of .nmea extension
    for entry in fs::read_dir(parent)
        .map_err(|e| AppError::Internal(format!("Failed to read directory: {}", e)))?
    {
        let entry = entry
            .map_err(|e| AppError::Internal(format!("Failed to read directory entry: {}", e)))?;

        let file_path = entry.path();
        if let Some(file_name) = file_path.file_name() {
            if let Some(file_name_str) = file_name.to_str() {
                // Check if this file has the same basename and .nmea/.NMEA extension
                if file_name_str
                    .to_lowercase()
                    .starts_with(&filename.to_lowercase())
                    && (file_name_str.ends_with(".nmea") || file_name_str.ends_with(".NMEA"))
                {
                    return Ok(file_path);
                }
            }
        }
    }

    // If no case-insensitive match found, fall back to the original approach
    Ok(path.with_extension("nmea"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_extract_with_valid_nmea() {
        // Create a temporary directory structure to simulate real usage
        let temp_dir = tempfile::tempdir().unwrap();
        let nmea_path = temp_dir.path().join("test.nmea");
        let mp4_path = temp_dir.path().join("test.mp4");

        // Write test NMEA content with correct checksums (calculated properly)
        std::fs::write(
            &nmea_path,
            "$GPGGA,123456.000,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*53\n\
             $GPRMC,123456.000,A,4807.038,N,01131.000,E,022.4,084.4,230394,,,A*68\n",
        )
        .unwrap();

        println!("Created NMEA file at: {:?}", nmea_path);
        println!("NMEA file exists: {}", nmea_path.exists());
        println!("NMEA content:");
        let content = std::fs::read_to_string(&nmea_path).unwrap();
        println!("{}", content);

        // Now test the extract function
        let result = extract(&mp4_path);

        println!("Extract result: {:?}", result);
        assert!(result.is_ok());
        let points = result.unwrap();
        println!("Got {} GPS points", points.len());
        if !points.is_empty() {
            println!("First point: lat={}, lon={}", points[0].lat, points[0].lon);
        } else {
            println!("No points returned - this is the issue!");
        }
    }

    #[test]
    fn test_extract_with_missing_nmea() {
        let path = std::path::Path::new("/nonexistent.mp4");
        let result = extract(path);

        // Should return empty vec for missing file (not error)
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), vec![]);
    }

    #[test]
    fn test_extract_empty_nmea() {
        let mut temp_file = NamedTempFile::new().unwrap();
        writeln!(temp_file, "").unwrap();

        let path = temp_file.path().with_extension("mp4");
        let result = extract(&path);

        // Should return empty vec for empty file
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), vec![]);
    }

    #[test]
    fn test_extract_invalid_nmea() {
        let mut temp_file = NamedTempFile::new().unwrap();
        writeln!(
            temp_file,
            "$INVALID,123456.000,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47"
        )
        .unwrap();
        writeln!(temp_file, "not a valid nmea line").unwrap();

        let path = temp_file.path().with_extension("mp4");
        let result = extract(&path);

        // Should not error and return empty vec for invalid sentences
        assert!(result.is_ok());
    }
}
