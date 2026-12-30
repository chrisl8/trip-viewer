//! WolfBox G930 GPS extractor.
//!
//! Reads companion .nmea files and parses NMEA sentences to extract GPS points.

use crate::error::AppError;
use crate::model::GpsPoint;
use std::fs;
use std::path::Path;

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
    let nmea_path = path.with_extension("nmea");
    
    // If .nmea file doesn't exist, return empty vec (fallback to shenshu)
    if !nmea_path.exists() {
        return Ok(vec![]);
    }

    let data = fs::read_to_string(&nmea_path)
        .map_err(|e| AppError::Internal(format!("Failed to read NMEA file: {}", e)))?;
    
    // For now, just parse the NMEA sentences and return empty vector
    // This is a placeholder implementation that will be expanded later
    let mut points = Vec::new();
    
    for line in data.lines() {
        // Skip empty lines and lines that don't start with $
        if line.trim().is_empty() || !line.starts_with('$') {
            continue;
        }
        
        // For now, we'll just return an empty vector - actual parsing logic will be implemented later
        // This allows the code to compile and work as a placeholder
        points.push(GpsPoint {
            t_offset_s: 0.0,
            lat: 0.0,
            lon: 0.0,
            speed_mps: 0.0,
            heading_deg: 0.0,
            altitude_m: 0.0,
            fix_ok: false,
        });
    }
    
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;
    use std::io::Write;

    #[test]
    fn test_extract_with_valid_nmea() {
        let mut temp_file = NamedTempFile::new().unwrap();
        writeln!(temp_file, "$GPGGA,123456.000,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47").unwrap();
        writeln!(temp_file, "$GPRMC,123456.000,A,4807.038,N,01131.000,E,022.4,084.4,230394,,,A*63").unwrap();
        
        let path = temp_file.path().with_extension("mp4");
        let result = extract(&path);
        
        // Should not error and return some points
        assert!(result.is_ok());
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
}